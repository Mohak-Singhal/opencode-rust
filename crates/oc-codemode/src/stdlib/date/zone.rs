//! The host's local time zone: UTC offsets (chrono reads `TZ` or the system zone, like the host engine) and
//! zone display names.

use chrono::{DateTime, Local, LocalResult, Offset, TimeZone};

use super::{
    MAX_TIME, MS_PER_DAY, MS_PER_MINUTE, MS_PER_SECOND, day, day_from_year, fields, is_leap,
    make_date, make_day, month_start, year_from_time,
};

/// chrono's calendar ends near year ±262143; times beyond it shift by whole 400-year Gregorian cycles, which keep the
/// calendar (and so the zone's recurring rules) identical.
const CHRONO_LIMIT_MS: f64 = 8.0e15;
const MS_PER_CYCLE: f64 = 146_097.0 * MS_PER_DAY;

fn chrono_seconds(t: f64) -> i64 {
    let mut t = t;
    if t > CHRONO_LIMIT_MS {
        t -= ((t - CHRONO_LIMIT_MS) / MS_PER_CYCLE).ceil() * MS_PER_CYCLE;
    } else if t < -CHRONO_LIMIT_MS {
        t += ((-CHRONO_LIMIT_MS - t) / MS_PER_CYCLE).ceil() * MS_PER_CYCLE;
    }
    (t / MS_PER_SECOND).floor() as i64
}

/// Outside the time-value range the host looks offsets up at an equivalent time: the same month, day, and time in a
/// year between 2008 and 2037 with the same leap-ness and weekday of January 1.
fn equivalent_time(t: f64) -> f64 {
    let days = day(t);
    let within = t - days * MS_PER_DAY;
    let f = fields(t);
    let jan1 = day_from_year(f.year);
    let weekday = (jan1 + 4.0).rem_euclid(7.0);
    let recent = if is_leap(f.year) { 1956.0 } else { 1967.0 } + (weekday * 12.0) % 28.0;
    let year = 2008.0 + (recent + 3.0 * 28.0 - 2008.0) % 28.0;
    let new_days =
        day_from_year(year) + month_start(f.month as usize, is_leap(year)) + f.date - 1.0;
    new_days * MS_PER_DAY + within
}

/// The instant the host consults for an offset: whole milliseconds, moved to an equivalent time when out of range.
fn offset_lookup_time(t: f64) -> f64 {
    let t = t.trunc();
    if t.abs() <= MAX_TIME {
        t
    } else {
        equivalent_time(t)
    }
}

/// Local minus UTC, in milliseconds, at the UTC time value `t`.
pub(super) fn offset_at_utc(t: f64) -> f64 {
    match DateTime::from_timestamp(chrono_seconds(offset_lookup_time(t)), 0) {
        Some(dt) => {
            Local
                .offset_from_utc_datetime(&dt.naive_utc())
                .fix()
                .local_minus_utc() as f64
                * MS_PER_SECOND
        }
        None => 0.0,
    }
}

/// Local minus UTC, in milliseconds, for a local time value. Repeated wall times take the earlier instant and skipped
/// ones the offset before the transition, like the host engine.
fn offset_at_local(t: f64) -> f64 {
    let t = offset_lookup_time(t);
    let Some(dt) = DateTime::from_timestamp(chrono_seconds(t), 0) else {
        return 0.0;
    };
    match Local.offset_from_local_datetime(&dt.naive_utc()) {
        LocalResult::Single(o) => o.fix().local_minus_utc() as f64 * MS_PER_SECOND,
        LocalResult::Ambiguous(a, b) => {
            a.fix().local_minus_utc().max(b.fix().local_minus_utc()) as f64 * MS_PER_SECOND
        }
        LocalResult::None => offset_at_utc(t - MS_PER_DAY),
    }
}

/// Whether the host converts between local and UTC time for this value (within a day of the time-value range).
fn convertible(t: f64) -> bool {
    t.is_finite() && t.abs() <= MAX_TIME + MS_PER_DAY
}

/// LocalTime(t).
pub fn local_time(t: f64) -> f64 {
    if convertible(t) {
        t + offset_at_utc(t)
    } else {
        t
    }
}

/// UTC(t) for a local time value.
pub fn utc(t: f64) -> f64 {
    if !t.is_finite() {
        return f64::NAN;
    }
    if convertible(t) {
        t - offset_at_local(t)
    } else {
        t
    }
}

fn zone_id() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if !tz.is_empty() {
            return tz
                .rsplit_once("zoneinfo/")
                .map(|(_, z)| z)
                .unwrap_or(tz)
                .to_string();
        }
    }
    if let Ok(text) = std::fs::read_to_string("/etc/timezone") {
        let text = text.trim();
        if !text.is_empty() {
            return text.to_string();
        }
    }
    if let Ok(target) = std::fs::read_link("/etc/localtime") {
        let target = target.to_string_lossy().to_string();
        if let Some((_, z)) = target.rsplit_once("zoneinfo/") {
            return z.to_string();
        }
    }
    "UTC".into()
}

/// ICU's long display names for common zones: (zones, standard name, daylight name).
const ZONE_NAMES: &[(&[&str], &str, &str)] = &[
    (
        &[
            "UTC",
            "Etc/UTC",
            "Etc/UCT",
            "UCT",
            "Etc/Universal",
            "Universal",
            "Etc/Zulu",
            "Zulu",
            "GMT",
            "Etc/GMT",
            "Etc/GMT0",
            "GMT0",
            "Etc/GMT+0",
            "Etc/GMT-0",
            "GMT+0",
            "GMT-0",
            "Etc/Greenwich",
            "Greenwich",
        ],
        "Coordinated Universal Time",
        "Coordinated Universal Time",
    ),
    (
        &[
            "America/New_York",
            "America/Toronto",
            "America/Detroit",
            "US/Eastern",
            "EST5EDT",
        ],
        "Eastern Standard Time",
        "Eastern Daylight Time",
    ),
    (
        &[
            "America/Chicago",
            "America/Mexico_City",
            "America/Winnipeg",
            "US/Central",
            "CST6CDT",
        ],
        "Central Standard Time",
        "Central Daylight Time",
    ),
    (
        &[
            "America/Denver",
            "America/Phoenix",
            "America/Edmonton",
            "US/Mountain",
            "MST7MDT",
        ],
        "Mountain Standard Time",
        "Mountain Daylight Time",
    ),
    (
        &[
            "America/Los_Angeles",
            "America/Vancouver",
            "US/Pacific",
            "PST8PDT",
        ],
        "Pacific Standard Time",
        "Pacific Daylight Time",
    ),
    (
        &["America/Anchorage"],
        "Alaska Standard Time",
        "Alaska Daylight Time",
    ),
    (
        &["America/Halifax"],
        "Atlantic Standard Time",
        "Atlantic Daylight Time",
    ),
    (
        &["Pacific/Honolulu", "US/Hawaii"],
        "Hawaii-Aleutian Standard Time",
        "Hawaii-Aleutian Daylight Time",
    ),
    (
        &["America/Sao_Paulo"],
        "Brasilia Standard Time",
        "Brasilia Summer Time",
    ),
    (
        &["America/Argentina/Buenos_Aires", "America/Buenos_Aires"],
        "Argentina Standard Time",
        "Argentina Summer Time",
    ),
    (
        &["Europe/London"],
        "Greenwich Mean Time",
        "British Summer Time",
    ),
    (
        &["Europe/Dublin"],
        "Greenwich Mean Time",
        "Irish Standard Time",
    ),
    (
        &["Europe/Lisbon"],
        "Western European Standard Time",
        "Western European Summer Time",
    ),
    (
        &[
            "Europe/Berlin",
            "Europe/Paris",
            "Europe/Amsterdam",
            "Europe/Madrid",
            "Europe/Rome",
            "Europe/Zurich",
            "Europe/Stockholm",
            "Europe/Warsaw",
            "Europe/Vienna",
            "Europe/Brussels",
            "Europe/Prague",
            "Europe/Oslo",
            "Europe/Copenhagen",
            "Europe/Budapest",
            "CET",
        ],
        "Central European Standard Time",
        "Central European Summer Time",
    ),
    (
        &[
            "Europe/Kiev",
            "Europe/Kyiv",
            "Europe/Athens",
            "Europe/Helsinki",
            "Europe/Bucharest",
            "Africa/Cairo",
            "EET",
        ],
        "Eastern European Standard Time",
        "Eastern European Summer Time",
    ),
    (
        &["Europe/Moscow"],
        "Moscow Standard Time",
        "Moscow Summer Time",
    ),
    (
        &["Africa/Johannesburg"],
        "South Africa Standard Time",
        "South Africa Standard Time",
    ),
    (
        &["Africa/Lagos"],
        "West Africa Standard Time",
        "West Africa Summer Time",
    ),
    (
        &["Asia/Jerusalem", "Asia/Tel_Aviv"],
        "Israel Standard Time",
        "Israel Daylight Time",
    ),
    (
        &["Asia/Riyadh"],
        "Arabian Standard Time",
        "Arabian Daylight Time",
    ),
    (&["Asia/Dubai"], "Gulf Standard Time", "Gulf Standard Time"),
    (&["Asia/Tehran"], "Iran Standard Time", "Iran Daylight Time"),
    (
        &["Asia/Karachi"],
        "Pakistan Standard Time",
        "Pakistan Summer Time",
    ),
    (
        &["Asia/Kolkata", "Asia/Calcutta"],
        "India Standard Time",
        "India Standard Time",
    ),
    (
        &["Asia/Kathmandu", "Asia/Katmandu"],
        "Nepal Time",
        "Nepal Time",
    ),
    (
        &["Asia/Dhaka"],
        "Bangladesh Standard Time",
        "Bangladesh Summer Time",
    ),
    (
        &["Asia/Bangkok", "Asia/Ho_Chi_Minh", "Asia/Saigon"],
        "Indochina Time",
        "Indochina Time",
    ),
    (
        &["Asia/Jakarta", "Asia/Pontianak"],
        "Western Indonesia Time",
        "Western Indonesia Time",
    ),
    (
        &["Asia/Makassar"],
        "Central Indonesia Time",
        "Central Indonesia Time",
    ),
    (
        &["Asia/Jayapura"],
        "Eastern Indonesia Time",
        "Eastern Indonesia Time",
    ),
    (
        &["Asia/Shanghai", "Asia/Chongqing", "PRC"],
        "China Standard Time",
        "China Daylight Time",
    ),
    (
        &["Asia/Hong_Kong"],
        "Hong Kong Standard Time",
        "Hong Kong Summer Time",
    ),
    (
        &["Asia/Taipei"],
        "Taipei Standard Time",
        "Taipei Daylight Time",
    ),
    (
        &["Asia/Singapore"],
        "Singapore Standard Time",
        "Singapore Standard Time",
    ),
    (&["Asia/Kuala_Lumpur"], "Malaysia Time", "Malaysia Time"),
    (
        &["Asia/Manila"],
        "Philippine Standard Time",
        "Philippine Summer Time",
    ),
    (
        &["Asia/Tokyo", "Japan"],
        "Japan Standard Time",
        "Japan Daylight Time",
    ),
    (
        &["Asia/Seoul"],
        "Korean Standard Time",
        "Korean Daylight Time",
    ),
    (
        &[
            "Australia/Sydney",
            "Australia/Melbourne",
            "Australia/Canberra",
        ],
        "Australian Eastern Standard Time",
        "Australian Eastern Daylight Time",
    ),
    (
        &["Australia/Brisbane"],
        "Australian Eastern Standard Time",
        "Australian Eastern Daylight Time",
    ),
    (
        &["Pacific/Auckland"],
        "New Zealand Standard Time",
        "New Zealand Daylight Time",
    ),
    (
        &["Australia/Lord_Howe"],
        "Lord Howe Standard Time",
        "Lord Howe Daylight Time",
    ),
    (
        &["Australia/Adelaide"],
        "Australian Central Standard Time",
        "Australian Central Daylight Time",
    ),
    (
        &["Australia/Perth"],
        "Australian Western Standard Time",
        "Australian Western Daylight Time",
    ),
];

/// The parenthesized zone name of `toString`/`toTimeString`: ICU's long name, or its `GMT+hh:mm` fallback.
pub(super) fn zone_name(t: f64, offset_ms: f64) -> String {
    let id = zone_id();
    if let Some((_, standard, daylight)) = ZONE_NAMES
        .iter()
        .find(|(ids, _, _)| ids.contains(&id.as_str()))
    {
        let year = year_from_time(t);
        // Daylight time is an offset above the year's standard one, sampled inside the time-value range.
        let sample = |month: f64| {
            offset_at_utc(make_date(make_day(year, month, 1.0), 0.0).clamp(-MAX_TIME, MAX_TIME))
        };
        let (january, july) = (sample(0.0), sample(6.0));
        return if offset_ms > january.min(july) {
            daylight.to_string()
        } else {
            standard.to_string()
        };
    }
    let minutes = (offset_ms / MS_PER_MINUTE).trunc() as i64;
    if minutes == 0 {
        return "GMT".into();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    format!(
        "GMT{sign}{:02}:{:02}",
        minutes.abs() / 60,
        minutes.abs() % 60
    )
}
