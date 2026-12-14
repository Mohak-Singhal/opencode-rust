//! ICU field-set selection: layout defaults, field sets, lengths and the hour cycle.

use super::options::{Components, Options};
use crate::interp::errors::JsResult;
use crate::value::Value;
use chrono::{DateTime, Datelike, Utc};
use chrono_tz::Tz;
use icu_datetime::DateTimeFormatterPreferences;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::options::{Alignment, Length, TimePrecision, YearStyle};

/// The component widths en-US output is padded to, including the ones the method implies by default.
pub(super) struct Defaults {
    pub(super) year: Option<String>,
    pub(super) month: Option<String>,
    pub(super) day: Option<String>,
    pub(super) hour: Option<String>,
    pub(super) minute: Option<String>,
    pub(super) second: Option<String>,
}

/// What to ask ICU for, decided from the components, the styles and the method's defaults.
pub(super) struct Layout {
    pub(super) date_fields: Option<DateFields>,
    pub(super) time_precision: Option<TimePrecision>,
    pub(super) length: Length,
    pub(super) has_year: bool,
    pub(super) two_digit_year: bool,
    pub(super) defaults: Defaults,
}

impl Layout {
    pub(super) fn new(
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

pub(super) fn field_set_builder(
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
pub(super) fn apply_hour_cycle(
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

fn style_length(style: Option<&str>) -> Length {
    match style {
        Some("full" | "long") => Length::Long,
        Some("medium") => Length::Medium,
        _ => Length::Short,
    }
}
