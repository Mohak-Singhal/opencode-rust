//! The `Date` string forms: ISO, `toString`/`toUTCString`, and the ICU-backed `toLocale*String` family.

use chrono::{DateTime, FixedOffset, NaiveDate};
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder};
use icu_datetime::options::Length;
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use icu_locale_core::Locale;
use writeable::Writeable;

use super::zone::{local_time, offset_at_utc, zone_name};
use super::{MS_PER_MINUTE, fields};

mod locale;

pub(super) use locale::locale_string;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// JavaScriptCore's year in `toString`-style output: at least four digits, signed when negative.
fn display_year(year: f64) -> String {
    let y = year as i64;
    if y < 0 {
        format!("-{:04}", -y)
    } else {
        format!("{y:04}")
    }
}

/// `Date.prototype.toISOString` of a finite time value.
pub fn iso_string(t: f64) -> String {
    let f = fields(t);
    let y = f.year as i64;
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        f.month as i64 + 1,
        f.date as i64,
        f.hours as i64,
        f.minutes as i64,
        f.seconds as i64,
        f.ms as i64
    )
}

/// The deterministic string form of a Date: ISO 8601 or "Invalid Date".
pub fn to_display(t: f64) -> String {
    if t.is_finite() {
        iso_string(t)
    } else {
        "Invalid Date".into()
    }
}

pub(super) fn date_string(t: f64) -> String {
    if !t.is_finite() {
        return "Invalid Date".into();
    }
    let f = fields(local_time(t));
    format!(
        "{} {} {:02} {}",
        WEEKDAYS[f.weekday as usize],
        MONTHS[f.month as usize],
        f.date as i64,
        display_year(f.year)
    )
}

pub(super) fn time_string(t: f64) -> String {
    if !t.is_finite() {
        return "Invalid Date".into();
    }
    let offset = offset_at_utc(t);
    let f = fields(t + offset);
    let minutes = (offset / MS_PER_MINUTE).trunc() as i64;
    let sign = if minutes < 0 { '-' } else { '+' };
    format!(
        "{:02}:{:02}:{:02} GMT{sign}{:02}{:02} ({})",
        f.hours as i64,
        f.minutes as i64,
        f.seconds as i64,
        minutes.abs() / 60,
        minutes.abs() % 60,
        zone_name(t, offset)
    )
}

pub(super) fn utc_string(t: f64) -> String {
    if !t.is_finite() {
        return "Invalid Date".into();
    }
    let f = fields(t);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[f.weekday as usize],
        f.date as i64,
        MONTHS[f.month as usize],
        display_year(f.year),
        f.hours as i64,
        f.minutes as i64,
        f.seconds as i64
    )
}

/// Returns `true` if CLDR has calendar data for `locale` (i.e. it does not fall back purely to `und`).
pub(crate) fn locale_has_cldr_data(locale: &Locale) -> bool {
    if locale.id.language.is_unknown() {
        return true;
    }
    let mut symbol = FieldSetBuilder::new();
    symbol.date_fields = Some(DateFields::M);
    symbol.length = Some(Length::Long);
    let Ok(field_set) = symbol.build_composite() else {
        return false;
    };
    let prefs: DateTimeFormatterPreferences = locale.into();
    let Ok(fmt) = DateTimeFormatter::try_new(prefs, field_set) else {
        return false;
    };
    let Some(sample) = NaiveDate::from_ymd_opt(2024, 3, 15).and_then(|d| d.and_hms_opt(0, 0, 0))
    else {
        return false;
    };
    let dt = DateTime::<FixedOffset>::from_naive_utc_and_offset(
        sample,
        FixedOffset::east_opt(0).expect("a zero offset is valid"),
    );
    fmt.format(&dt).write_to_string().as_ref() != "M03"
}

fn normalize_intl_date(text: String, strip_era: bool, strip_leading_zero_dates: bool) -> String {
    let text = if strip_era {
        text.replace(" BC", "").replace(" AD", "")
    } else {
        text
    };
    let text = text.replace(['\u{202f}', '\u{00a0}'], " ");
    if !strip_leading_zero_dates {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            let before = start.checked_sub(1).and_then(|j| chars.get(j)).copied();
            let after = chars.get(i).copied();
            let date_boundary = |c: Option<char>| {
                matches!(
                    c,
                    None | Some('/') | Some('.') | Some('-') | Some(',') | Some(' ')
                )
            };
            if len == 2 && chars[start] == '0' && date_boundary(before) && date_boundary(after) {
                out.push(chars[start + 1]);
            } else {
                out.extend(chars[start..i].iter());
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}
