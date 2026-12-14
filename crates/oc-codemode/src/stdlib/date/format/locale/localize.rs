//! Zoned time localization and the post-formatting fixes that match Bun's output.

use crate::interp::errors::{JsResult, range_error};
use crate::stdlib::date::{MS_PER_SECOND, fields};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder};
use icu_datetime::options::Length;
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use writeable::Writeable;

/// The time handed to ICU.
pub(super) struct Localized {
    /// Wall-clock time at the zone's offset.
    pub(super) local: DateTime<FixedOffset>,
    /// The zoned time, when chrono-tz has rules for the year (through 2037).
    pub(super) zoned: Option<DateTime<Tz>>,
    /// For years past chrono-tz's range: the (formatted, actual) year to substitute after formatting.
    pub(super) expanded_year: Option<(i32, i32)>,
}

pub(super) fn localize(
    t: f64,
    instant: Option<DateTime<Utc>>,
    timezone: Tz,
) -> JsResult<Localized> {
    if let Some(instant) = instant
        && instant.year() <= 2037
    {
        let zoned = instant.with_timezone(&timezone);
        let offset = zoned.offset().fix();
        Ok(Localized {
            local: instant.with_timezone(&offset),
            zoned: Some(zoned),
            expanded_year: None,
        })
    } else if let Some(instant) = instant {
        // Beyond 2037 chrono-tz drops DST rules; compute offset using 2024 same calendar month/day.
        let zone_reference = NaiveDate::from_ymd_opt(2024, instant.month(), instant.day())
            .and_then(|date| {
                date.and_hms_nano_opt(
                    instant.hour(),
                    instant.minute(),
                    instant.second(),
                    instant.nanosecond(),
                )
            })
            .unwrap_or_else(|| instant.naive_utc());
        let offset = timezone.offset_from_utc_datetime(&zone_reference);
        let fixed_offset = FixedOffset::east_opt(offset.fix().local_minus_utc())
            .ok_or_else(|| range_error("Invalid time zone offset"))?;
        let local_dt = instant.with_timezone(&fixed_offset);
        Ok(Localized {
            local: local_dt,
            zoned: None,
            expanded_year: Some((local_dt.year(), local_dt.year())),
        })
    } else {
        localize_expanded(t, timezone)
    }
}

/// Times outside chrono's range: format a representative year in the same 400-year cycle.
fn localize_expanded(t: f64, timezone: Tz) -> JsResult<Localized> {
    let utc = fields(t);
    let representative_year = 2000 + (utc.year as i64).rem_euclid(400) as i32;
    let naive = NaiveDate::from_ymd_opt(representative_year, utc.month as u32 + 1, utc.date as u32)
        .and_then(|date| {
            date.and_hms_milli_opt(
                utc.hours as u32,
                utc.minutes as u32,
                utc.seconds as u32,
                utc.ms as u32,
            )
        })
        .ok_or_else(|| range_error("Invalid Date"))?;
    // chrono-tz carries explicit transitions only through 2037. For
    // expanded ECMAScript years use the current recurring rule for the
    // same month/day, while retaining the 400-year projection for the
    // calendar fields and weekday passed to ICU.
    let zone_reference = NaiveDate::from_ymd_opt(2024, utc.month as u32 + 1, utc.date as u32)
        .and_then(|date| {
            date.and_hms_milli_opt(
                utc.hours as u32,
                utc.minutes as u32,
                utc.seconds as u32,
                utc.ms as u32,
            )
        })
        .unwrap_or(naive);
    let offset = timezone.offset_from_utc_datetime(&zone_reference);
    let fixed_offset = FixedOffset::east_opt(offset.fix().local_minus_utc())
        .ok_or_else(|| range_error("Invalid time zone offset"))?;
    let representative = DateTime::<FixedOffset>::from_naive_utc_and_offset(naive, fixed_offset);
    let actual_local = fields(t + offset.fix().local_minus_utc() as f64 * MS_PER_SECOND);
    Ok(Localized {
        local: representative,
        zoned: None,
        expanded_year: Some((representative.year(), actual_local.year as i32)),
    })
}

/// Rewrites the formatted year: the actual year for expanded years, two digits for `2-digit`.
pub(super) fn substitute_year(
    formatted: String,
    two_digit_year: bool,
    expanded_year: Option<(i32, i32)>,
    local: &DateTime<FixedOffset>,
) -> String {
    if let Some((representative, actual)) = expanded_year {
        let display_year = if actual <= 0 { 1 - actual } else { actual };
        let target = if two_digit_year {
            format!("{:02}", display_year.rem_euclid(100))
        } else {
            display_year.to_string()
        };
        formatted.replace(&representative.to_string(), &target)
    } else if two_digit_year {
        let y = local.year_ce().1 as i32;
        let short = format!("{:02}", y.rem_euclid(100));
        let y_str = y.to_string();
        if y >= 100 {
            formatted.replace(&y_str, &short)
        } else {
            replace_year_token(formatted, &y_str, &short)
        }
    } else {
        formatted
    }
}

/// Replace the standalone year token in the date section without touching month/day/time digits.
fn replace_year_token(formatted: String, y_str: &str, short: &str) -> String {
    let date_end = formatted
        .find(", ")
        .or_else(|| formatted.find(" at "))
        .unwrap_or(formatted.len());
    let bytes = formatted.as_bytes();
    let mut found = None;
    let mut pos = 0;
    while let Some(rel) = formatted[pos..date_end].find(y_str) {
        let idx = pos + rel;
        let end = idx + y_str.len();
        let prev_ok = idx == 0 || !bytes[idx - 1].is_ascii_digit();
        let next_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if prev_ok && next_ok {
            found = Some((idx, end));
        }
        pos = idx + 1;
    }
    if let Some((start, end)) = found {
        let mut s = formatted.clone();
        s.replace_range(start..end, short);
        s
    } else {
        formatted
    }
}

/// Replaces the long month (`DateFields::M`) or weekday (`DateFields::E`) name with its first letter.
pub(super) fn narrow_symbol(
    formatted: String,
    locale_prefs: DateTimeFormatterPreferences,
    date_fields: DateFields,
    local: &DateTime<FixedOffset>,
) -> JsResult<String> {
    let mut symbol = FieldSetBuilder::new();
    symbol.date_fields = Some(date_fields);
    symbol.length = Some(Length::Long);
    let name = DateTimeFormatter::try_new(
        locale_prefs,
        symbol
            .build_composite()
            .map_err(|_| range_error("Unsupported date options"))?,
    )
    .map(|f| f.format(local).write_to_string().into_owned())
    .map_err(|_| range_error("Unsupported locale"))?;
    Ok(formatted.replace(&name, &name.chars().next().unwrap_or_default().to_string()))
}

/// `weekday: "short"` in a long-length pattern: swap the long weekday name for the short one.
pub(super) fn shorten_weekday(
    formatted: String,
    locale_prefs: DateTimeFormatterPreferences,
    local: &DateTime<FixedOffset>,
) -> String {
    let mut long_sym = FieldSetBuilder::new();
    long_sym.date_fields = Some(DateFields::E);
    long_sym.length = Some(Length::Long);
    let mut short_sym = FieldSetBuilder::new();
    short_sym.date_fields = Some(DateFields::E);
    short_sym.length = Some(Length::Short);
    if let (Ok(lf), Ok(sf)) = (
        long_sym
            .build_composite()
            .ok()
            .map(|fs| DateTimeFormatter::try_new(locale_prefs, fs))
            .transpose(),
        short_sym
            .build_composite()
            .ok()
            .map(|fs| DateTimeFormatter::try_new(locale_prefs, fs))
            .transpose(),
    ) {
        if let (Some(lf), Some(sf)) = (lf, sf) {
            let long_wd = lf.format(local).write_to_string().into_owned();
            let short_wd = sf.format(local).write_to_string().into_owned();
            formatted.replace(&long_wd, &short_wd)
        } else {
            formatted
        }
    } else {
        formatted
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComponentWidth {
    Exact,
    Numeric,
    TwoDigit,
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(super) fn pad_us_two_digit_components(
    text: String,
    month: &Option<String>,
    day: &Option<String>,
    year: &Option<String>,
    hour: &Option<String>,
    minute: &Option<String>,
    second: &Option<String>,
    is_h23: bool,
) -> String {
    // ICU4X's column alignment does not match per-component numeric vs 2-digit widths.
    // In the en-US pattern components appear in month/day/year/hour/minute/second order.
    let mut widths = Vec::new();
    let push_width = |w: &Option<String>, out: &mut Vec<ComponentWidth>| match w.as_deref() {
        Some("2-digit") => out.push(ComponentWidth::TwoDigit),
        Some("numeric") => out.push(ComponentWidth::Numeric),
        _ => {}
    };
    push_width(month, &mut widths);
    push_width(day, &mut widths);
    if year.is_some() {
        widths.push(ComponentWidth::Exact);
    }
    if matches!(hour.as_deref(), Some("2-digit")) {
        widths.push(ComponentWidth::TwoDigit);
    } else if matches!(hour.as_deref(), Some("numeric")) {
        widths.push(if is_h23 {
            ComponentWidth::Exact
        } else {
            ComponentWidth::Numeric
        });
    }
    let push_clock_tail = |w: &Option<String>, out: &mut Vec<ComponentWidth>| match w.as_deref() {
        Some("2-digit") => out.push(ComponentWidth::TwoDigit),
        Some("numeric") => out.push(ComponentWidth::Exact),
        _ => {}
    };
    push_clock_tail(minute, &mut widths);
    push_clock_tail(second, &mut widths);
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 4);
    let mut i = 0;
    let mut component = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let digits = &chars[start..i];
            match widths.get(component).copied() {
                Some(ComponentWidth::TwoDigit) if digits.len() == 1 => {
                    out.push('0');
                    out.extend(digits.iter());
                }
                Some(ComponentWidth::Numeric) if digits.len() == 2 && digits[0] == '0' => {
                    out.push(digits[1]);
                }
                _ => out.extend(digits.iter()),
            }
            component += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}
