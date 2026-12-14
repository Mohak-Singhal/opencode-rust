//! `toLocaleString`, `toLocaleDateString` and `toLocaleTimeString`: option parsing, the ICU field set, and the
//! post-formatting fixes that match Bun's output.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::options::{Alignment, Length, SubsecondDigits, TimePrecision, YearStyle};
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use icu_locale_core::Locale;
use writeable::Writeable;

use super::{locale_has_cldr_data, normalize_intl_date};
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, range_error, type_error};
use crate::object::{Obj, get};
use crate::stdlib::date::{MS_PER_SECOND, fields};
use crate::stdlib::number::to_number;
use crate::value::{PropKey, Value};

pub(in crate::stdlib::date) fn locale_string(
    name: &str,
    t: f64,
    args: &[Value],
) -> JsResult<String> {
    if !t.is_finite() {
        return Ok("Invalid Date".into());
    }
    let locale = requested_locale(args.first().cloned().unwrap_or(Value::Undefined))?;
    let locale = Locale::try_from_str(&locale).map_err(|_| range_error("Invalid language tag"))?;
    let options = Options(match args.get(1) {
        Some(Value::Object(o)) => Some(o.clone()),
        _ => None,
    });
    let (date_style, time_style) = styles(name, &options)?;
    let c = Components::read(&options)?;
    let timezone = time_zone(&options)?;
    let layout = Layout::new(name, &c, date_style, time_style);
    let instant = DateTime::from_timestamp_millis(t as i64);
    let expanded_timestamp = instant.is_none_or(|dt| dt.year() > 2037);
    let effective_zone_name = c.zone_name.clone().or_else(|| match time_style {
        Some("full") => Some("long".into()),
        Some("long") => Some("short".into()),
        _ => None,
    });
    let field_set = field_set_builder(
        &c,
        &layout,
        instant,
        expanded_timestamp,
        effective_zone_name.as_deref(),
        timezone,
    )
    .build_composite()
    .map_err(|_| range_error("Unsupported date/time component options"))?;
    let mut locale_prefs: DateTimeFormatterPreferences = (&locale).into();
    let requested_h24 = apply_hour_cycle(&mut locale_prefs, &options)?;
    let Localized {
        local,
        zoned: zoned_input,
        expanded_year,
    } = localize(t, instant, timezone)?;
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
    let formatted = if layout.has_year {
        substitute_year(formatted, layout.two_digit_year, expanded_year, &local)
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
    let formatted = if c.month.as_deref() == Some("narrow") {
        narrow_symbol(formatted, locale_prefs, DateFields::M, &local)?
    } else {
        formatted
    };
    let formatted = if c.weekday.as_deref() == Some("narrow") {
        narrow_symbol(formatted, locale_prefs, DateFields::E, &local)?
    } else if c.weekday.as_deref() == Some("short") && layout.length == Length::Long {
        shorten_weekday(formatted, locale_prefs, &local)
    } else {
        formatted
    };
    let is_h23 = matches!(
        locale_prefs.hour_cycle,
        Some(icu_datetime::preferences::HourCycle::H23)
    );
    let is_en_us = locale.to_string().starts_with("en-US");
    let has_two_digit_date =
        c.month.as_deref() == Some("2-digit") || c.day.as_deref() == Some("2-digit");
    let strip_leading_zero_dates = !layout.two_digit_year
        && (is_en_us
            || (!has_two_digit_date
                && !matches!(locale.id.language.as_str(), "fr")
                && !locale.to_string().starts_with("en-GB")));
    let formatted = normalize_intl_date(formatted, c.era.is_none(), strip_leading_zero_dates);
    let formatted = if is_en_us && date_style.is_none() && time_style.is_none() {
        let d = &layout.defaults;
        pad_us_two_digit_components(
            formatted, &d.month, &d.day, &d.year, &d.hour, &d.minute, &d.second, is_h23,
        )
    } else {
        formatted
    };
    Ok(formatted)
}

/// The locale tag from the `locales` argument: the first array entry CLDR has data for, else `en-US`.
fn requested_locale(locale_value: Value) -> JsResult<String> {
    Ok(match locale_value {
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
    })
}

/// The `options` argument, when it is an object.
struct Options(Option<Obj>);

impl Options {
    fn get(&self, key: &str) -> JsResult<Value> {
        match self.0.as_ref() {
            Some(o) => get(o, &PropKey::str(key)),
            None => Ok(Value::Undefined),
        }
    }

    /// Reads a string option restricted to `allowed`; `undefined` is `None`.
    fn component(&self, key: &str, allowed: &[&str]) -> JsResult<Option<String>> {
        let value = self.get(key)?;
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
    }
}

fn style(value: &Value) -> JsResult<Option<&'static str>> {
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
}

/// Reads and validates `dateStyle`/`timeStyle` against the method and the component options.
fn styles(name: &str, options: &Options) -> JsResult<(Option<&'static str>, Option<&'static str>)> {
    let date_style = options.get("dateStyle")?;
    let time_style = options.get("timeStyle")?;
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
        && options.0.as_ref().is_some_and(|o| {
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
    Ok((date_style, time_style))
}

/// The date/time component options, read in spec order.
struct Components {
    weekday: Option<String>,
    era: Option<String>,
    year: Option<String>,
    month: Option<String>,
    day: Option<String>,
    hour: Option<String>,
    minute: Option<String>,
    second: Option<String>,
    frac_digits: Option<SubsecondDigits>,
    zone_name: Option<String>,
}

impl Components {
    fn read(options: &Options) -> JsResult<Self> {
        let weekday = options.component("weekday", &["narrow", "short", "long"])?;
        let era = options.component("era", &["narrow", "short", "long"])?;
        let year = options.component("year", &["2-digit", "numeric"])?;
        let month =
            options.component("month", &["2-digit", "numeric", "narrow", "short", "long"])?;
        let day = options.component("day", &["2-digit", "numeric"])?;
        let hour = options.component("hour", &["2-digit", "numeric"])?;
        let minute = options.component("minute", &["2-digit", "numeric"])?;
        let second = options.component("second", &["2-digit", "numeric"])?;
        let frac_digits = fractional_second_digits(options)?;
        let zone_name = options.component(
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
        Ok(Self {
            weekday,
            era,
            year,
            month,
            day,
            hour,
            minute,
            second,
            frac_digits,
            zone_name,
        })
    }

    fn has_date(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    fn has_time(&self) -> bool {
        self.hour.is_some()
            || self.minute.is_some()
            || self.second.is_some()
            || self.frac_digits.is_some()
    }
}

fn fractional_second_digits(options: &Options) -> JsResult<Option<SubsecondDigits>> {
    Ok(match options.get("fractionalSecondDigits")? {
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
    })
}

fn time_zone(options: &Options) -> JsResult<Tz> {
    Ok(match options.get("timeZone")? {
        Value::String(s) => s
            .to_rust()
            .parse::<Tz>()
            .map_err(|_| range_error("Invalid time zone specified"))?,
        // Bun's Intl default is fixed to the runtime's startup default here;
        // tests that mutate process TZ after startup keep UTC for Intl.
        Value::Undefined => chrono_tz::UTC,
        _ => return Err(range_error("Invalid time zone specified")),
    })
}

/// The component widths en-US output is padded to, including the ones the method implies by default.
struct Defaults {
    year: Option<String>,
    month: Option<String>,
    day: Option<String>,
    hour: Option<String>,
    minute: Option<String>,
    second: Option<String>,
}

/// What to ask ICU for, decided from the components, the styles and the method's defaults.
struct Layout {
    date_fields: Option<DateFields>,
    time_precision: Option<TimePrecision>,
    length: Length,
    has_year: bool,
    two_digit_year: bool,
    defaults: Defaults,
}

impl Layout {
    fn new(
        name: &str,
        c: &Components,
        date_style: Option<&'static str>,
        time_style: Option<&'static str>,
    ) -> Self {
        let has_date_component = c.has_date();
        let has_time_component = c.has_time();
        let mut date_fields = date_fields_for(c);
        let mut time_precision = if let Some(ssd) = c.frac_digits {
            Some(TimePrecision::Subsecond(ssd))
        } else if c.second.is_some() {
            Some(TimePrecision::Second)
        } else if c.minute.is_some() {
            Some(TimePrecision::Minute)
        } else if c.hour.is_some() {
            Some(TimePrecision::Hour)
        } else {
            None
        };
        let mut defaults = Defaults {
            year: c.year.clone(),
            month: c.month.clone(),
            day: c.day.clone(),
            hour: c.hour.clone(),
            minute: c.minute.clone(),
            second: c.second.clone(),
        };
        if date_style.is_none() && time_style.is_none() {
            if !has_date_component
                && (name == "toLocaleDateString"
                    || (name == "toLocaleString" && !has_time_component))
            {
                date_fields = Some(DateFields::YMD);
                defaults.year.get_or_insert_with(|| "numeric".into());
                defaults.month.get_or_insert_with(|| "numeric".into());
                defaults.day.get_or_insert_with(|| "numeric".into());
            }
            if !has_time_component
                && (name == "toLocaleTimeString"
                    || (name == "toLocaleString" && !has_date_component))
            {
                time_precision = Some(TimePrecision::Second);
                defaults.hour.get_or_insert_with(|| "numeric".into());
                defaults.minute.get_or_insert_with(|| "numeric".into());
                defaults.second.get_or_insert_with(|| "numeric".into());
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
        let has_year = c.year.is_some()
            || date_style.is_some()
            || matches!(
                date_fields,
                Some(DateFields::Y | DateFields::YM | DateFields::YMD | DateFields::YMDE)
            );
        let two_digit_year = c.year.as_deref() == Some("2-digit")
            || (date_style == Some("short") && c.year.is_none());
        Self {
            date_fields,
            time_precision,
            length: format_length(c, date_style, time_style),
            has_year,
            two_digit_year,
            defaults,
        }
    }
}

fn date_fields_for(c: &Components) -> Option<DateFields> {
    match (
        c.year.is_some(),
        c.month.is_some(),
        c.day.is_some(),
        c.weekday.is_some(),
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
    }
}

/// The ICU length: from the style, then overridden by the month and weekday widths.
fn format_length(
    c: &Components,
    date_style: Option<&'static str>,
    time_style: Option<&'static str>,
) -> Length {
    let mut length = if let Some(ds) = date_style {
        style_length(Some(ds))
    } else if let Some(ts) = time_style {
        style_length(Some(ts))
    } else {
        Length::Short
    };
    if let Some(month) = &c.month {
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
    if matches!(c.weekday.as_deref(), Some("long" | "narrow")) {
        length = Length::Long;
    } else if c.weekday.is_some() && c.month.is_none() && c.year.is_none() && c.day.is_none() {
        length = Length::Short;
    }
    length
}

fn field_set_builder(
    c: &Components,
    layout: &Layout,
    instant: Option<DateTime<Utc>>,
    expanded_timestamp: bool,
    zone_name: Option<&str>,
    timezone: Tz,
) -> FieldSetBuilder {
    let mut builder = FieldSetBuilder::new();
    builder.date_fields = layout.date_fields;
    builder.time_precision = layout.time_precision;
    builder.length = Some(layout.length);
    if layout.has_year {
        builder.year_style = Some(if c.era.is_some() {
            YearStyle::WithEra
        } else if layout.two_digit_year
            && instant.is_some_and(|dt| dt.year() > 0 && dt.year() <= 2037)
        {
            YearStyle::NoEra
        } else {
            YearStyle::Full
        });
    }
    if c.day.as_deref() == Some("2-digit")
        || c.month.as_deref() == Some("2-digit")
        || c.minute.as_deref() == Some("2-digit")
        || c.hour.as_deref() == Some("2-digit")
        || c.second.as_deref() == Some("2-digit")
    {
        builder.alignment = Some(Alignment::Column);
    }
    builder.zone_style = zone_name.map(|name| match name {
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
    builder
}

/// Applies `hour12` or `hourCycle` to the preferences; returns whether `h24` was requested.
fn apply_hour_cycle(
    locale_prefs: &mut DateTimeFormatterPreferences,
    options: &Options,
) -> JsResult<bool> {
    let mut requested_h24 = false;
    if let Value::Bool(hour12) = options.get("hour12")? {
        locale_prefs.hour_cycle = Some(if hour12 {
            icu_datetime::preferences::HourCycle::H12
        } else {
            icu_datetime::preferences::HourCycle::H23
        });
    } else if let Some(hour_cycle) =
        options.component("hourCycle", &["h11", "h12", "h23", "h24"])?
    {
        requested_h24 = hour_cycle == "h24";
        locale_prefs.hour_cycle = Some(match hour_cycle.as_str() {
            "h11" => icu_datetime::preferences::HourCycle::H11,
            "h12" => icu_datetime::preferences::HourCycle::H12,
            "h23" => icu_datetime::preferences::HourCycle::H23,
            // ICU4X has no h24 cycle; h23 is adjusted to 24 at hour 0 below.
            _ => icu_datetime::preferences::HourCycle::H23,
        });
    }
    Ok(requested_h24)
}

/// The time handed to ICU.
struct Localized {
    /// Wall-clock time at the zone's offset.
    local: DateTime<FixedOffset>,
    /// The zoned time, when chrono-tz has rules for the year (through 2037).
    zoned: Option<DateTime<Tz>>,
    /// For years past chrono-tz's range: the (formatted, actual) year to substitute after formatting.
    expanded_year: Option<(i32, i32)>,
}

fn localize(t: f64, instant: Option<DateTime<Utc>>, timezone: Tz) -> JsResult<Localized> {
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
fn substitute_year(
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
fn narrow_symbol(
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
fn shorten_weekday(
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
