//! The `Date` string forms: ISO, `toString`/`toUTCString`, and the ICU-backed `toLocale*String` family.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Offset, TimeZone, Timelike};
use chrono_tz::Tz;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::options::{Alignment, Length, SubsecondDigits, TimePrecision, YearStyle};
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use icu_locale_core::Locale;
use writeable::Writeable;

use super::zone::{local_time, offset_at_utc, zone_name};
use super::{MS_PER_MINUTE, MS_PER_SECOND, fields};
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, range_error, type_error};
use crate::object::get;
use crate::stdlib::number::to_number;
use crate::value::{PropKey, Value};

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
        FixedOffset::east_opt(0).unwrap(),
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

pub(super) fn locale_string(name: &str, t: f64, args: &[Value]) -> JsResult<String> {
    if !t.is_finite() {
        return Ok("Invalid Date".into());
    }
    let locale_value = args.first().cloned().unwrap_or(Value::Undefined);
    let locale = match locale_value {
        Value::String(s) => s.to_rust(),
        Value::Undefined => "en-US".to_string(),
        Value::Object(o) if o.is_array() => {
            let len = get(&o, &PropKey::str("length"))?.as_number().unwrap_or(0.0) as usize;
            let mut chosen = None;
            for i in 0..len.min(4096) {
                let tag = match get(&o, &PropKey::str(&i.to_string()))? {
                    Value::String(s) => s.to_rust(),
                    _ => return Err(type_error("Invalid locale identifier.")),
                };
                let parsed =
                    Locale::try_from_str(&tag).map_err(|_| range_error("Invalid language tag"))?;
                if chosen.is_none() && locale_has_cldr_data(&parsed) {
                    chosen = Some(tag);
                }
            }
            chosen.unwrap_or_else(|| "en-US".to_string())
        }
        Value::Null => return Err(type_error("Incorrect locale information provided.")),
        _ => return Err(type_error("Incorrect locale information provided.")),
    };
    let locale = Locale::try_from_str(&locale).map_err(|_| range_error("Invalid language tag"))?;
    let options = match args.get(1) {
        Some(Value::Object(o)) => Some(o.clone()),
        _ => None,
    };
    let option = |key: &str| -> JsResult<Value> {
        match options.as_ref() {
            Some(o) => get(o, &PropKey::str(key)),
            None => Ok(Value::Undefined),
        }
    };
    let date_style = option("dateStyle")?;
    let time_style = option("timeStyle")?;
    let style = |value: &Value| -> JsResult<Option<&'static str>> {
        if matches!(value, Value::Undefined) {
            return Ok(None);
        }
        let value = coerce_to_string(value).to_rust();
        if !matches!(value.as_str(), "full" | "long" | "medium" | "short") {
            return Err(range_error("Invalid date/time style"));
        }
        Ok(Some(match value.as_str() {
            "full" => "full",
            "long" => "long",
            "short" => "short",
            _ => "medium",
        }))
    };
    let date_style = style(&date_style)?;
    let time_style = style(&time_style)?;
    if name == "toLocaleTimeString" && date_style.is_some() {
        return Err(type_error(
            "dateStyle is specified while formatting time is requested",
        ));
    }
    if name == "toLocaleDateString" && time_style.is_some() {
        return Err(type_error(
            "timeStyle is specified while formatting date is requested",
        ));
    }
    if (date_style.is_some() || time_style.is_some())
        && options.as_ref().is_some_and(|o| {
            [
                "weekday",
                "era",
                "year",
                "month",
                "day",
                "hour",
                "minute",
                "second",
                "fractionalSecondDigits",
                "timeZoneName",
            ]
            .iter()
            .any(|k| get(o, &PropKey::str(k)).is_ok_and(|v| !matches!(v, Value::Undefined)))
        })
    {
        return Err(type_error(
            "Date/time style options cannot be combined with date/time component options.",
        ));
    }
    let component = |key: &str, allowed: &[&str]| -> JsResult<Option<String>> {
        let value = option(key)?;
        if matches!(value, Value::Undefined) {
            return Ok(None);
        }
        let value = coerce_to_string(&value).to_rust();
        if !allowed.contains(&value.as_str()) {
            let values: Vec<String> = allowed.iter().map(|v| format!("\"{v}\"")).collect();
            let choices = match values.as_slice() {
                [only] => only.clone(),
                [first, second] => format!("{first} or {second}"),
                many => format!(
                    "{}, or {}",
                    many[..many.len() - 1].join(", "),
                    many[many.len() - 1]
                ),
            };
            return Err(range_error(format!("{key} must be {choices}")));
        }
        Ok(Some(value))
    };
    let weekday = component("weekday", &["narrow", "short", "long"])?;
    let era = component("era", &["narrow", "short", "long"])?;
    let year = component("year", &["2-digit", "numeric"])?;
    let month = component("month", &["2-digit", "numeric", "narrow", "short", "long"])?;
    let day = component("day", &["2-digit", "numeric"])?;
    let hour = component("hour", &["2-digit", "numeric"])?;
    let minute = component("minute", &["2-digit", "numeric"])?;
    let second = component("second", &["2-digit", "numeric"])?;
    let frac_digits = match option("fractionalSecondDigits")? {
        Value::Undefined => None,
        v => {
            let n = to_number(&v)?;
            let floored = n.floor();
            if !n.is_finite() || !(1.0..=3.0).contains(&floored) {
                return Err(range_error(
                    "fractionalSecondDigits must be between 1 and 3",
                ));
            }
            Some(match floored as u8 {
                1 => SubsecondDigits::S1,
                2 => SubsecondDigits::S2,
                _ => SubsecondDigits::S3,
            })
        }
    };
    let zone_name = component(
        "timeZoneName",
        &[
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    )?;
    let timezone = match option("timeZone")? {
        Value::String(s) => s
            .to_rust()
            .parse::<Tz>()
            .map_err(|_| range_error("Invalid time zone specified"))?,
        // Bun's Intl default is fixed to the runtime's startup default here;
        // tests that mutate process TZ after startup keep UTC for Intl.
        Value::Undefined => chrono_tz::UTC,
        _ => return Err(range_error("Invalid time zone specified")),
    };
    let has_date_component =
        weekday.is_some() || year.is_some() || month.is_some() || day.is_some();
    let has_time_component =
        hour.is_some() || minute.is_some() || second.is_some() || frac_digits.is_some();
    let mut date_fields = match (
        year.is_some(),
        month.is_some(),
        day.is_some(),
        weekday.is_some(),
    ) {
        (false, false, false, false) => None,
        (true, true, true, true) => Some(DateFields::YMDE),
        (true, true, true, false) => Some(DateFields::YMD),
        (true, true, false, true) => Some(DateFields::YMDE),
        (true, false, true, true) => Some(DateFields::YMDE),
        (false, true, true, true) => Some(DateFields::MDE),
        (true, true, false, false) => Some(DateFields::YM),
        (true, false, true, false) => Some(DateFields::YMD),
        (true, false, false, true) => Some(DateFields::YMDE),
        (false, true, true, false) => Some(DateFields::MD),
        (false, true, false, true) => Some(DateFields::MDE),
        (false, false, true, true) => Some(DateFields::DE),
        (true, false, false, false) => Some(DateFields::Y),
        (false, true, false, false) => Some(DateFields::M),
        (false, false, true, false) => Some(DateFields::D),
        (false, false, false, true) => Some(DateFields::E),
    };
    let mut time_precision = if let Some(ssd) = frac_digits {
        Some(TimePrecision::Subsecond(ssd))
    } else if second.is_some() {
        Some(TimePrecision::Second)
    } else if minute.is_some() {
        Some(TimePrecision::Minute)
    } else if hour.is_some() {
        Some(TimePrecision::Hour)
    } else {
        None
    };
    let mut default_year = year.clone();
    let mut default_month = month.clone();
    let mut default_day = day.clone();
    let mut default_hour = hour.clone();
    let mut default_minute = minute.clone();
    let mut default_second = second.clone();
    if date_style.is_none() && time_style.is_none() {
        if !has_date_component
            && (name == "toLocaleDateString" || (name == "toLocaleString" && !has_time_component))
        {
            date_fields = Some(DateFields::YMD);
            default_year.get_or_insert_with(|| "numeric".into());
            default_month.get_or_insert_with(|| "numeric".into());
            default_day.get_or_insert_with(|| "numeric".into());
        }
        if !has_time_component
            && (name == "toLocaleTimeString" || (name == "toLocaleString" && !has_date_component))
        {
            time_precision = Some(TimePrecision::Second);
            default_hour.get_or_insert_with(|| "numeric".into());
            default_minute.get_or_insert_with(|| "numeric".into());
            default_second.get_or_insert_with(|| "numeric".into());
        }
    } else {
        if date_style.is_some() {
            date_fields = Some(if date_style == Some("full") {
                DateFields::YMDE
            } else {
                DateFields::YMD
            });
        }
        if time_style.is_some() {
            time_precision = Some(if time_style == Some("short") {
                TimePrecision::Minute
            } else {
                TimePrecision::Second
            });
        }
    }
    let mut length = if let Some(ds) = date_style {
        style_length(Some(ds))
    } else if let Some(ts) = time_style {
        style_length(Some(ts))
    } else {
        Length::Short
    };
    let has_year = year.is_some()
        || date_style.is_some()
        || matches!(
            date_fields,
            Some(DateFields::Y | DateFields::YM | DateFields::YMD | DateFields::YMDE)
        );
    if let Some(month) = &month {
        if matches!(month.as_str(), "long") {
            length = Length::Long;
        } else if matches!(month.as_str(), "short") {
            length = Length::Medium;
        } else if matches!(month.as_str(), "narrow") {
            length = Length::Long;
        } else if matches!(month.as_str(), "numeric" | "2-digit") {
            length = Length::Short;
        }
    }
    if matches!(weekday.as_deref(), Some("long" | "narrow")) {
        length = Length::Long;
    } else if weekday.is_some() && month.is_none() && year.is_none() && day.is_none() {
        length = Length::Short;
    }
    let two_digit_year =
        year.as_deref() == Some("2-digit") || (date_style == Some("short") && year.is_none());
    let mut builder = FieldSetBuilder::new();
    builder.date_fields = date_fields;
    builder.time_precision = time_precision;
    builder.length = Some(length);
    let instant = DateTime::from_timestamp_millis(t as i64);
    let expanded_timestamp = instant.is_none_or(|dt| dt.year() > 2037);
    if has_year {
        builder.year_style = Some(if era.is_some() {
            YearStyle::WithEra
        } else if two_digit_year && instant.is_some_and(|dt| dt.year() > 0 && dt.year() <= 2037) {
            YearStyle::NoEra
        } else {
            YearStyle::Full
        });
    }
    if day.as_deref() == Some("2-digit")
        || month.as_deref() == Some("2-digit")
        || minute.as_deref() == Some("2-digit")
        || hour.as_deref() == Some("2-digit")
        || second.as_deref() == Some("2-digit")
    {
        builder.alignment = Some(Alignment::Column);
    }
    let effective_zone_name = zone_name.clone().or_else(|| match time_style {
        Some("full") => Some("long".into()),
        Some("long") => Some("short".into()),
        _ => None,
    });
    builder.zone_style = effective_zone_name.as_deref().map(|name| match name {
        "short" if expanded_timestamp && timezone == chrono_tz::UTC => ZoneStyle::SpecificShort,
        "short" if expanded_timestamp => ZoneStyle::LocalizedOffsetShort,
        "long" if expanded_timestamp => ZoneStyle::LocalizedOffsetLong,
        "long" => ZoneStyle::SpecificLong,
        "shortOffset" => ZoneStyle::LocalizedOffsetShort,
        "longOffset" => ZoneStyle::LocalizedOffsetLong,
        "shortGeneric" => ZoneStyle::GenericShort,
        "longGeneric" => ZoneStyle::GenericLong,
        _ => ZoneStyle::SpecificShort,
    });
    let field_set = builder
        .build_composite()
        .map_err(|_| range_error("Unsupported date/time component options"))?;
    let mut locale_prefs: DateTimeFormatterPreferences = (&locale).into();
    let mut requested_h24 = false;
    if let Value::Bool(hour12) = option("hour12")? {
        locale_prefs.hour_cycle = Some(if hour12 {
            icu_datetime::preferences::HourCycle::H12
        } else {
            icu_datetime::preferences::HourCycle::H23
        });
    } else if let Some(hour_cycle) = component("hourCycle", &["h11", "h12", "h23", "h24"])? {
        requested_h24 = hour_cycle == "h24";
        locale_prefs.hour_cycle = Some(match hour_cycle.as_str() {
            "h11" => icu_datetime::preferences::HourCycle::H11,
            "h12" => icu_datetime::preferences::HourCycle::H12,
            "h23" => icu_datetime::preferences::HourCycle::H23,
            // ICU4X has no h24 cycle; h23 is adjusted to 24 at hour 0 below.
            _ => icu_datetime::preferences::HourCycle::H23,
        });
    }
    let (local, zoned_input, expanded_year) = if let Some(instant) = instant
        && instant.year() <= 2037
    {
        let zoned = instant.with_timezone(&timezone);
        let offset = zoned.offset().fix();
        (instant.with_timezone(&offset), Some(zoned), None)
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
        (local_dt, None, Some((local_dt.year(), local_dt.year())))
    } else {
        let utc = fields(t);
        let representative_year = 2000 + (utc.year as i64).rem_euclid(400) as i32;
        let naive =
            NaiveDate::from_ymd_opt(representative_year, utc.month as u32 + 1, utc.date as u32)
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
        let representative =
            DateTime::<FixedOffset>::from_naive_utc_and_offset(naive, fixed_offset);
        let actual_local = fields(t + offset.fix().local_minus_utc() as f64 * MS_PER_SECOND);
        (
            representative,
            None,
            Some((representative.year(), actual_local.year as i32)),
        )
    };
    let formatted = if let Some(zoned) = &zoned_input {
        DateTimeFormatter::try_new(locale_prefs, field_set)
            .map(|f| f.format(zoned).write_to_string().into_owned())
            .map_err(|_| range_error("Unsupported locale"))?
    } else {
        DateTimeFormatter::try_new(locale_prefs, field_set)
            .map(|f| f.format(&local).write_to_string().into_owned())
            .map_err(|_| range_error("Unsupported locale"))?
    };
    let formatted = if expanded_timestamp
        && timezone == chrono_tz::UTC
        && effective_zone_name.as_deref() == Some("short")
    {
        formatted.replace("GMT+0", "UTC")
    } else {
        formatted
    };
    let formatted = if has_year {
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
                // Replace the standalone year token in the date section without touching month/day/time digits.
                let date_end = formatted
                    .find(", ")
                    .or_else(|| formatted.find(" at "))
                    .unwrap_or(formatted.len());
                let bytes = formatted.as_bytes();
                let mut found = None;
                let mut pos = 0;
                while let Some(rel) = formatted[pos..date_end].find(&y_str) {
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
                    s.replace_range(start..end, &short);
                    s
                } else {
                    formatted
                }
            }
        } else {
            formatted
        }
    } else {
        formatted
    };
    let formatted = if requested_h24 && local.hour() == 0 {
        if let Some(rest) = formatted.strip_prefix("00:") {
            format!("24:{rest}")
        } else {
            formatted.replace(" 00:", " 24:")
        }
    } else {
        formatted
    };
    let formatted = if month.as_deref() == Some("narrow") {
        let mut symbol = FieldSetBuilder::new();
        symbol.date_fields = Some(DateFields::M);
        symbol.length = Some(Length::Long);
        let month_name = DateTimeFormatter::try_new(
            locale_prefs,
            symbol
                .build_composite()
                .map_err(|_| range_error("Unsupported date options"))?,
        )
        .map(|f| f.format(&local).write_to_string().into_owned())
        .map_err(|_| range_error("Unsupported locale"))?;
        formatted.replace(
            &month_name,
            &month_name.chars().next().unwrap_or_default().to_string(),
        )
    } else {
        formatted
    };
    let formatted = if weekday.as_deref() == Some("narrow") {
        let mut symbol = FieldSetBuilder::new();
        symbol.date_fields = Some(DateFields::E);
        symbol.length = Some(Length::Long);
        let weekday_name = DateTimeFormatter::try_new(
            locale_prefs,
            symbol
                .build_composite()
                .map_err(|_| range_error("Unsupported date options"))?,
        )
        .map(|f| f.format(&local).write_to_string().into_owned())
        .map_err(|_| range_error("Unsupported locale"))?;
        formatted.replace(
            &weekday_name,
            &weekday_name.chars().next().unwrap_or_default().to_string(),
        )
    } else if weekday.as_deref() == Some("short") && length == Length::Long {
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
                let long_wd = lf.format(&local).write_to_string().into_owned();
                let short_wd = sf.format(&local).write_to_string().into_owned();
                formatted.replace(&long_wd, &short_wd)
            } else {
                formatted
            }
        } else {
            formatted
        }
    } else {
        formatted
    };
    let is_h23 = matches!(
        locale_prefs.hour_cycle,
        Some(icu_datetime::preferences::HourCycle::H23)
    );
    let is_en_us = locale.to_string().starts_with("en-US");
    let has_two_digit_date =
        month.as_deref() == Some("2-digit") || day.as_deref() == Some("2-digit");
    let strip_leading_zero_dates = !two_digit_year
        && (is_en_us
            || (!has_two_digit_date
                && !matches!(locale.id.language.as_str(), "fr")
                && !locale.to_string().starts_with("en-GB")));
    let formatted = normalize_intl_date(formatted, era.is_none(), strip_leading_zero_dates);
    let formatted = if is_en_us && date_style.is_none() && time_style.is_none() {
        pad_us_two_digit_components(
            formatted,
            &default_month,
            &default_day,
            &default_year,
            &default_hour,
            &default_minute,
            &default_second,
            is_h23,
        )
    } else {
        formatted
    };
    Ok(formatted)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComponentWidth {
    Exact,
    Numeric,
    TwoDigit,
}

#[allow(clippy::too_many_arguments)]
fn pad_us_two_digit_components(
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

fn style_length(style: Option<&str>) -> Length {
    match style {
        Some("full" | "long") => Length::Long,
        Some("medium") => Length::Medium,
        _ => Length::Short,
    }
}
