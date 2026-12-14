//! `toLocaleString`, `toLocaleDateString` and `toLocaleTimeString`: option parsing, the ICU field set, and the
//! post-formatting fixes that match Bun's output.

use crate::interp::errors::{JsResult, range_error};
use crate::stdlib::date::format::normalize_intl_date;
use crate::value::Value;
use chrono::{DateTime, Datelike, Timelike};
use icu_datetime::fieldsets::builder::DateFields;
use icu_datetime::options::Length;
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use icu_locale_core::Locale;
use writeable::Writeable;

mod layout;
mod localize;
mod options;

use layout::{Layout, apply_hour_cycle, field_set_builder};
use localize::{
    Localized, localize, narrow_symbol, pad_us_two_digit_components, shorten_weekday,
    substitute_year,
};
use options::{Components, Options, requested_locale, styles, time_zone};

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
