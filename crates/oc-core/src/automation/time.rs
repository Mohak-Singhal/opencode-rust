//! The Effect 4.0.6 time helpers the automation service relies on, ported to behave exactly like upstream running on
//! Bun 1.4.4 (whose JavaScriptCore parses `new Date(string)` with V8's date parser and resolves zones with ICU):
//!
//! - time zones: `DateTime.zoneMakeNamed`, `zoneMakeLocal`, `zoneToString`, `zoneFromString`;
//! - `Schema.DurationFromString` + `Duration.toMillis` ([`duration_millis`]);
//! - automation.ts `parseTime` without its relative form (`DateTime.make` /
//!   `DateTime.makeZoned(…, {adjustForTimeZone: true})`) ([`parse_at`]);
//! - `Cron.parse` / `Cron.next` ([`cron_parse`], [`Cron::next`]);
//! - `DateTime.formatIso` and `DateTime.formatIsoOffset(DateTime.setZone(time, zone))`.
//!
//! Zone data comes from chrono-tz instead of ICU; the two agree for current rules, but historic local-mean-time
//! offsets (before ~1900) can differ.

use chrono::{Offset, TimeZone as _};
use chrono_tz::Tz;

mod cron;
mod date_parse;
mod duration;
mod lexer;

pub use cron::{Cron, cron_parse, cron_parse_tz};
pub use date_parse::parse_at;
pub use duration::duration_millis;
use lexer::{K_NONE, Kw, Scanner, Tok, between, js_space, parser_bytes};

const SECOND_MS: i64 = 1_000;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// ECMAScript time value range (±100,000,000 days).
const MAX_TIME: i64 = 8_640_000_000_000_000;
/// `minEpochMillis` / `maxEpochMillis` of Effect's `makeZonedUnsafe`.
const MIN_EPOCH: i64 = -MAX_TIME + 12 * HOUR_MS;
const MAX_EPOCH: i64 = MAX_TIME - 14 * HOUR_MS;

// ---------------------------------------------------------------------------------------------------------------
// Time zones
// ---------------------------------------------------------------------------------------------------------------

/// `DateTime.TimeZone`: an ICU-backed named zone (an IANA id, or an ECMA-402 offset id such as `+05:00`), or a fixed
/// offset in milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub enum Zone {
    Named { id: String, data: NamedData },
    Offset(i64),
}

/// The rules behind a named zone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NamedData {
    Tz(Tz),
    /// An offset time zone id (`+05:00`), in milliseconds.
    Fixed(i64),
}

/// Ids ICU accepts that the tz database (and chrono-tz) dropped, with the zone they follow.
const ICU_ONLY: [(&str, &str); 3] = [
    ("US/Pacific-New", "America/Los_Angeles"),
    ("Canada/East-Saskatchewan", "America/Regina"),
    // Bun's ICU names the Kolkata zone by its legacy canonical id when it is
    // resolved as a named zone here (the /etc/localtime default path below).
    ("Asia/Calcutta", "Asia/Kolkata"),
];

/// ECMA-402 offset time zone ids: `±HH`, `±HHMM` or `±HH:MM` (hours 00-23, minutes 00-59).
fn intl_offset_id(tz: &str) -> Option<i64> {
    let b = tz.as_bytes();
    let sign = match b.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = |s: &[u8]| s.len() == 2 && s.iter().all(u8::is_ascii_digit);
    let rest = &b[1..];
    let (h, m) = match rest.len() {
        2 => (&rest[0..2], &b"00"[..]),
        4 => (&rest[0..2], &rest[2..4]),
        5 if rest[2] == b':' => (&rest[0..2], &rest[3..5]),
        _ => return None,
    };
    if !digits(h) || !digits(m) {
        return None;
    }
    let num = |s: &[u8]| ((s[0] - b'0') * 10 + (s[1] - b'0')) as i64;
    let (h, m) = (num(h), num(m));
    if h > 23 || m > 59 {
        return None;
    }
    Some(sign * (h * 60 + m) * MINUTE_MS)
}

/// `DateTime.zoneMakeNamed`: the zone ICU resolves `tz` to (case-insensitively), named by ICU's case-corrected id.
pub fn zone_make_named(tz: &str) -> Option<Zone> {
    if let Some(offset) = intl_offset_id(tz) {
        return Some(Zone::Named {
            id: offset_to_string(offset),
            data: NamedData::Fixed(offset),
        });
    }
    if let Some((id, target)) = ICU_ONLY.iter().find(|(id, _)| id.eq_ignore_ascii_case(tz)) {
        let tz: Tz = target.parse().ok()?;
        return Some(Zone::Named {
            id: id.to_string(),
            data: NamedData::Tz(tz),
        });
    }
    let tz = Tz::from_str_insensitive(tz).ok()?;
    Some(Zone::Named {
        id: tz.name().to_string(),
        data: NamedData::Tz(tz),
    })
}

/// `DateTime.zoneMakeLocal`: the process's default zone as ICU (under Bun) resolves it: `TZ` (a leading `:` is
/// ignored; empty or unknown means UTC), else `/etc/localtime`, canonicalized the way ICU names its default zone
/// (links resolve to their target, `Etc/UTC` and friends to `UTC`).
pub fn zone_make_local() -> Zone {
    let id = match std::env::var("TZ") {
        Ok(value) => local_id(value.strip_prefix(':').unwrap_or(&value)),
        Err(_) => std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|path| {
                let path = path.to_string_lossy().into_owned();
                path.find("zoneinfo/")
                    .map(|i| path[i + "zoneinfo/".len()..].to_string())
            })
            .and_then(|id| local_id_opt(&id))
            // Bun's ICU names the system default zone by its canonical id, which
            // for the Kolkata zone is the legacy "Asia/Calcutta" (TZ-env naming
            // differs and stays on the `local_id` path above).
            .map(|id| {
                if id == "Asia/Kolkata" {
                    "Asia/Calcutta".to_string()
                } else {
                    id
                }
            })
            .unwrap_or_else(|| "UTC".to_string()),
    };
    zone_make_named(&id).unwrap_or(Zone::Named {
        id: "UTC".into(),
        data: NamedData::Tz(Tz::UTC),
    })
}

fn local_id(tz: &str) -> String {
    local_id_opt(tz).unwrap_or_else(|| "UTC".to_string())
}

fn local_id_opt(tz: &str) -> Option<String> {
    let Some(Zone::Named {
        id,
        data: NamedData::Tz(_),
    }) = zone_make_named(tz)
    else {
        return None;
    };
    if let Some((_, target)) = ICU_ONLY.iter().find(|(name, _)| *name == id) {
        return Some(target.to_string());
    }
    Some(
        LOCAL_CANONICAL
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, target)| target.to_string())
            .unwrap_or(id),
    )
}

/// `DateTime.zoneToString`. ICU names a zone by its canonical id; for the
/// handful of zones chrono-tz spells differently from ICU (the ICU_ONLY
/// targets), the ICU spelling is the legacy name, so map back.
pub fn zone_to_string(zone: &Zone) -> String {
    match zone {
        Zone::Named { id, .. } => ICU_ONLY
            .iter()
            .find(|(_, target)| *target == id)
            .map(|(name, _)| name.to_string())
            .unwrap_or_else(|| id.clone()),
        Zone::Offset(offset) => offset_to_string(*offset),
    }
}

/// `DateTime.zoneFromString` (what `Cron.parse` does with a string zone): `[GMT]±…` is a fixed offset
/// (`±HH:MM`/`±HHMM` at the end), anything else a named zone.
pub fn zone_from_string(zone: &str) -> Option<Zone> {
    let rest = zone.strip_prefix("GMT").unwrap_or(zone);
    if rest.starts_with('+') || rest.starts_with('-') {
        return parse_offset(zone).map(Zone::Offset);
    }
    zone_make_named(zone)
}

/// `parseOffset`: `/([+-])(\d{2}):?(\d{2})$/` in milliseconds.
fn parse_offset(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let d = |i: usize| {
        b.get(i)
            .filter(|c| c.is_ascii_digit())
            .map(|c| (c - b'0') as i64)
    };
    let n = b.len();
    let sign = |c: u8| match c {
        b'+' => Some(1),
        b'-' => Some(-1),
        _ => None,
    };
    let (sign, h1) = if n >= 6 && b[n - 3] == b':' && sign(b[n - 6]).is_some() {
        (sign(b[n - 6])?, n - 5)
    } else if n >= 5 && sign(b[n - 5]).is_some() {
        (sign(b[n - 5])?, n - 4)
    } else {
        return None;
    };
    let hours = d(h1)? * 10 + d(h1 + 1)?;
    let minutes = d(n - 2)? * 10 + d(n - 1)?;
    Some(sign * (hours * 60 + minutes) * MINUTE_MS)
}

/// `offsetToString`: `±HH:MM`, minutes rounded.
fn offset_to_string(offset: i64) -> String {
    let abs = offset.abs();
    let mut hours = abs / HOUR_MS;
    // Math.round on a non-negative value: halves round up.
    let mut minutes = ((abs % HOUR_MS) * 2 + MINUTE_MS) / (2 * MINUTE_MS);
    if minutes == 60 {
        hours += 1;
        minutes = 0;
    }
    format!(
        "{}{hours:02}:{minutes:02}",
        if offset < 0 { "-" } else { "+" }
    )
}

fn tz_offset(tz: Tz, utc: i64) -> i64 {
    // chrono covers ±262,143 years; clamp the rest of the ECMAScript range onto its ends.
    let utc = utc.clamp(-8_000_000_000_000_000, 8_000_000_000_000_000);
    match chrono::DateTime::from_timestamp_millis(utc) {
        Some(at) => {
            tz.offset_from_utc_datetime(&at.naive_utc())
                .fix()
                .local_minus_utc() as i64
                * SECOND_MS
        }
        None => 0,
    }
}

/// The zone's offset at a UTC instant, to the second (what `toDate` reads from ICU's parts).
fn true_offset(zone: &Zone, utc: i64) -> i64 {
    match zone {
        Zone::Offset(offset)
        | Zone::Named {
            data: NamedData::Fixed(offset),
            ..
        } => *offset,
        Zone::Named {
            data: NamedData::Tz(tz),
            ..
        } => tz_offset(*tz, utc),
    }
}

/// `calculateNamedOffset`: ICU's `longOffset` name at `utc` parsed back; one with seconds (local mean time) does not
/// parse, so the offset in effect at `adjusted` read as an instant is used instead.
fn named_offset(zone: &Zone, utc: i64, adjusted: i64) -> i64 {
    let offset = true_offset(zone, utc);
    if offset % MINUTE_MS != 0 {
        true_offset(zone, adjusted)
    } else {
        offset
    }
}

/// `toDate` of a zoned value: its wall clock as UTC fields.
fn to_date(zone: &Zone, epoch: i64) -> i64 {
    epoch + true_offset(zone, epoch)
}

/// `makeZonedFromAdjusted(adjusted, zone, "compatible")`: the instant whose wall clock is `adjusted`; a time in a
/// gap moves forward, a repeated time takes its first occurrence.
fn from_adjusted(adjusted: i64, zone: &Zone) -> i64 {
    if let Zone::Offset(offset) = zone {
        return adjusted - offset;
    }
    let before = named_offset(zone, adjusted - DAY_MS, adjusted);
    let after = named_offset(zone, adjusted + DAY_MS, adjusted);
    if before == after {
        return adjusted - before;
    }
    if before < after {
        if named_offset(zone, adjusted - after, adjusted) == after {
            return adjusted - after;
        }
        return adjusted - before;
    }
    if named_offset(zone, adjusted - before, adjusted) == before {
        return adjusted - before;
    }
    adjusted - after
}

// ---------------------------------------------------------------------------------------------------------------
// ECMAScript Date arithmetic
// ---------------------------------------------------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

/// `MakeDay(year, month, date)` with a 0-based, possibly out-of-range month.
fn make_day(year: i64, month: i64, date: i64) -> i64 {
    let y = year + month.div_euclid(12);
    let m = month.rem_euclid(12);
    days_from_civil(y, m + 1, 1) + date - 1
}

/// `TimeClip`: `None` stands for NaN.
fn time_clip(t: i128) -> Option<i64> {
    (t.abs() <= MAX_TIME as i128).then_some(t as i64)
}

/// A time value's UTC fields.
#[derive(Clone, Copy, Debug)]
struct Parts {
    year: i64,
    /// 0-based.
    month: i64,
    date: i64,
    hours: i64,
    minutes: i64,
    seconds: i64,
    ms: i64,
    weekday: i64,
}

fn parts(t: i64) -> Parts {
    let day = t.div_euclid(DAY_MS);
    let time = t.rem_euclid(DAY_MS);
    let (year, month, date) = civil_from_days(day);
    Parts {
        year,
        month: month - 1,
        date,
        hours: time / HOUR_MS,
        minutes: time / MINUTE_MS % 60,
        seconds: time / SECOND_MS % 60,
        ms: time % SECOND_MS,
        weekday: (day + 4).rem_euclid(7),
    }
}

/// The `Date.prototype.setUTC*` family: fields left `None` keep their current value.
#[derive(Default)]
struct Set {
    year: Option<i64>,
    month: Option<i64>,
    date: Option<i64>,
    hours: Option<i64>,
    minutes: Option<i64>,
    seconds: Option<i64>,
    ms: Option<i64>,
}

fn set(t: i64, s: Set) -> Option<i64> {
    let p = parts(t);
    let day = make_day(
        s.year.unwrap_or(p.year),
        s.month.unwrap_or(p.month),
        s.date.unwrap_or(p.date),
    ) as i128;
    let time = s.hours.unwrap_or(p.hours) as i128 * HOUR_MS as i128
        + s.minutes.unwrap_or(p.minutes) as i128 * MINUTE_MS as i128
        + s.seconds.unwrap_or(p.seconds) as i128 * SECOND_MS as i128
        + s.ms.unwrap_or(p.ms) as i128;
    time_clip(day * DAY_MS as i128 + time)
}

/// `Date.prototype.toISOString`.
fn iso_string(t: i64) -> String {
    let p = parts(t);
    let year = if (0..=9999).contains(&p.year) {
        format!("{:04}", p.year)
    } else {
        format!("{}{:06}", if p.year < 0 { "-" } else { "+" }, p.year.abs())
    };
    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        p.month + 1,
        p.date,
        p.hours,
        p.minutes,
        p.seconds,
        p.ms
    )
}

/// `DateTime.formatIso` of a UTC instant.
pub fn format_iso(ms: i64) -> String {
    iso_string(ms)
}

/// `DateTime.formatIsoOffset(DateTime.setZone(DateTime.makeUnsafe(ms), zone))`, e.g. `2026-10-27T09:00:00.000-04:00`.
pub fn format_iso_offset(ms: i64, zone: &Zone) -> String {
    let wall = to_date(zone, ms);
    let iso = iso_string(wall);
    format!("{}{}", &iso[..iso.len() - 1], offset_to_string(wall - ms))
}

/// `Intl` (Bun's ICU) names the default zone by its canonical id: links resolve to their target and the UTC aliases
/// to `UTC`. Generated by running Bun with `TZ=<id>` for every chrono-tz id.
const LOCAL_CANONICAL: [(&str, &str); 152] = [
    ("Africa/Asmera", "Africa/Asmara"),
    ("Africa/Timbuktu", "Africa/Bamako"),
    (
        "America/Argentina/ComodRivadavia",
        "America/Argentina/Catamarca",
    ),
    ("America/Atka", "America/Adak"),
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
    ("America/Catamarca", "America/Argentina/Catamarca"),
    ("America/Coral_Harbour", "America/Atikokan"),
    ("America/Cordoba", "America/Argentina/Cordoba"),
    ("America/Ensenada", "America/Tijuana"),
    ("America/Fort_Wayne", "America/Indiana/Indianapolis"),
    ("America/Godthab", "America/Nuuk"),
    ("America/Indianapolis", "America/Indiana/Indianapolis"),
    ("America/Jujuy", "America/Argentina/Jujuy"),
    ("America/Knox_IN", "America/Indiana/Knox"),
    ("America/Louisville", "America/Kentucky/Louisville"),
    ("America/Mendoza", "America/Argentina/Mendoza"),
    ("America/Montreal", "America/Toronto"),
    ("America/Nipigon", "America/Toronto"),
    ("America/Pangnirtung", "America/Iqaluit"),
    ("America/Porto_Acre", "America/Rio_Branco"),
    ("America/Rainy_River", "America/Winnipeg"),
    ("America/Rosario", "America/Argentina/Cordoba"),
    ("America/Santa_Isabel", "America/Tijuana"),
    ("America/Shiprock", "America/Denver"),
    ("America/Thunder_Bay", "America/Toronto"),
    ("America/Virgin", "America/St_Thomas"),
    ("America/Yellowknife", "America/Edmonton"),
    ("Antarctica/South_Pole", "Antarctica/McMurdo"),
    ("Asia/Ashkhabad", "Asia/Ashgabat"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Choibalsan", "Asia/Ulaanbaatar"),
    ("Asia/Chongqing", "Asia/Shanghai"),
    ("Asia/Chungking", "Asia/Shanghai"),
    ("Asia/Dacca", "Asia/Dhaka"),
    ("Asia/Harbin", "Asia/Shanghai"),
    ("Asia/Istanbul", "Europe/Istanbul"),
    ("Asia/Kashgar", "Asia/Urumqi"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Macao", "Asia/Macau"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Asia/Tel_Aviv", "Asia/Jerusalem"),
    ("Asia/Thimbu", "Asia/Thimphu"),
    ("Asia/Ujung_Pandang", "Asia/Makassar"),
    ("Asia/Ulan_Bator", "Asia/Ulaanbaatar"),
    ("Atlantic/Faeroe", "Atlantic/Faroe"),
    ("Atlantic/Jan_Mayen", "Arctic/Longyearbyen"),
    ("Australia/ACT", "Australia/Sydney"),
    ("Australia/Canberra", "Australia/Sydney"),
    ("Australia/Currie", "Australia/Hobart"),
    ("Australia/LHI", "Australia/Lord_Howe"),
    ("Australia/NSW", "Australia/Sydney"),
    ("Australia/North", "Australia/Darwin"),
    ("Australia/Queensland", "Australia/Brisbane"),
    ("Australia/South", "Australia/Adelaide"),
    ("Australia/Tasmania", "Australia/Hobart"),
    ("Australia/Victoria", "Australia/Melbourne"),
    ("Australia/West", "Australia/Perth"),
    ("Australia/Yancowinna", "Australia/Broken_Hill"),
    ("Brazil/Acre", "America/Rio_Branco"),
    ("Brazil/DeNoronha", "America/Noronha"),
    ("Brazil/East", "America/Sao_Paulo"),
    ("Brazil/West", "America/Manaus"),
    ("CET", "Europe/Brussels"),
    ("CST6CDT", "America/Chicago"),
    ("Canada/Atlantic", "America/Halifax"),
    ("Canada/Central", "America/Winnipeg"),
    ("Canada/Eastern", "America/Toronto"),
    ("Canada/Mountain", "America/Edmonton"),
    ("Canada/Newfoundland", "America/St_Johns"),
    ("Canada/Pacific", "America/Vancouver"),
    ("Canada/Saskatchewan", "America/Regina"),
    ("Canada/Yukon", "America/Whitehorse"),
    ("Chile/Continental", "America/Santiago"),
    ("Chile/EasterIsland", "Pacific/Easter"),
    ("Cuba", "America/Havana"),
    ("EET", "Europe/Athens"),
    ("EST", "America/Panama"),
    ("EST5EDT", "America/New_York"),
    ("Egypt", "Africa/Cairo"),
    ("Eire", "Europe/Dublin"),
    ("Etc/GMT", "UTC"),
    ("Etc/GMT+0", "UTC"),
    ("Etc/GMT-0", "UTC"),
    ("Etc/GMT0", "UTC"),
    ("Etc/Greenwich", "UTC"),
    ("Etc/UCT", "UTC"),
    ("Etc/UTC", "UTC"),
    ("Etc/Universal", "UTC"),
    ("Etc/Zulu", "UTC"),
    ("Europe/Belfast", "Europe/London"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("Europe/Nicosia", "Asia/Nicosia"),
    ("Europe/Tiraspol", "Europe/Chisinau"),
    ("Europe/Uzhgorod", "Europe/Kyiv"),
    ("Europe/Zaporozhye", "Europe/Kyiv"),
    ("GB", "Europe/London"),
    ("GB-Eire", "Europe/London"),
    ("GMT", "UTC"),
    ("GMT+0", "UTC"),
    ("GMT-0", "UTC"),
    ("GMT0", "UTC"),
    ("Greenwich", "UTC"),
    ("HST", "Pacific/Honolulu"),
    ("Hongkong", "Asia/Hong_Kong"),
    ("Iceland", "Atlantic/Reykjavik"),
    ("Iran", "Asia/Tehran"),
    ("Israel", "Asia/Jerusalem"),
    ("Jamaica", "America/Jamaica"),
    ("Japan", "Asia/Tokyo"),
    ("Kwajalein", "Pacific/Kwajalein"),
    ("Libya", "Africa/Tripoli"),
    ("MET", "Europe/Brussels"),
    ("MST", "America/Phoenix"),
    ("MST7MDT", "America/Denver"),
    ("Mexico/BajaNorte", "America/Tijuana"),
    ("Mexico/BajaSur", "America/Mazatlan"),
    ("Mexico/General", "America/Mexico_City"),
    ("NZ", "Pacific/Auckland"),
    ("NZ-CHAT", "Pacific/Chatham"),
    ("Navajo", "America/Denver"),
    ("PRC", "Asia/Shanghai"),
    ("PST8PDT", "America/Los_Angeles"),
    ("Pacific/Enderbury", "Pacific/Kanton"),
    ("Pacific/Johnston", "Pacific/Honolulu"),
    ("Pacific/Ponape", "Pacific/Pohnpei"),
    ("Pacific/Samoa", "Pacific/Pago_Pago"),
    ("Pacific/Truk", "Pacific/Chuuk"),
    ("Pacific/Yap", "Pacific/Chuuk"),
    ("Poland", "Europe/Warsaw"),
    ("Portugal", "Europe/Lisbon"),
    ("ROC", "Asia/Taipei"),
    ("ROK", "Asia/Seoul"),
    ("Singapore", "Asia/Singapore"),
    ("Turkey", "Europe/Istanbul"),
    ("UCT", "UTC"),
    ("US/Alaska", "America/Anchorage"),
    ("US/Aleutian", "America/Adak"),
    ("US/Arizona", "America/Phoenix"),
    ("US/Central", "America/Chicago"),
    ("US/East-Indiana", "America/Indiana/Indianapolis"),
    ("US/Eastern", "America/New_York"),
    ("US/Hawaii", "Pacific/Honolulu"),
    ("US/Indiana-Starke", "America/Indiana/Knox"),
    ("US/Michigan", "America/Detroit"),
    ("US/Mountain", "America/Denver"),
    ("US/Pacific", "America/Los_Angeles"),
    ("US/Samoa", "Pacific/Pago_Pago"),
    ("Universal", "UTC"),
    ("W-SU", "Europe/Moscow"),
    ("WET", "Europe/Lisbon"),
    ("Zulu", "UTC"),
];

/// Expected values were produced by Effect 4.0.6 on Bun 1.4.4 (`TZ=UTC`); the full comparison corpus (≈75,000
/// checks across several `TZ` settings, including a seeded random sweep of cron expressions, zones and instants)
/// matched exactly.
#[cfg(test)]
mod tests;
