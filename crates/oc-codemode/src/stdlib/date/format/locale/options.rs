//! Option parsing for `toLocale*String`: locale tag, style and component options, and the time zone.

use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, range_error, type_error};
use crate::object::{Obj, get};
use crate::stdlib::date::format::locale_has_cldr_data;
use crate::stdlib::number::to_number;
use crate::value::{PropKey, Value};
use chrono_tz::Tz;
use icu_datetime::options::SubsecondDigits;
use icu_locale_core::Locale;

/// The locale tag from the `locales` argument: the first array entry CLDR has data for, else `en-US`.
pub(super) fn requested_locale(locale_value: Value) -> JsResult<String> {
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
pub(super) struct Options(pub(super) Option<Obj>);

impl Options {
    pub(super) fn get(&self, key: &str) -> JsResult<Value> {
        match self.0.as_ref() {
            Some(o) => get(o, &PropKey::str(key)),
            None => Ok(Value::Undefined),
        }
    }

    /// Reads a string option restricted to `allowed`; `undefined` is `None`.
    pub(super) fn component(&self, key: &str, allowed: &[&str]) -> JsResult<Option<String>> {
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

pub(super) fn style(value: &Value) -> JsResult<Option<&'static str>> {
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
pub(super) fn styles(
    name: &str,
    options: &Options,
) -> JsResult<(Option<&'static str>, Option<&'static str>)> {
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
pub(super) struct Components {
    pub(super) weekday: Option<String>,
    pub(super) era: Option<String>,
    pub(super) year: Option<String>,
    pub(super) month: Option<String>,
    pub(super) day: Option<String>,
    pub(super) hour: Option<String>,
    pub(super) minute: Option<String>,
    pub(super) second: Option<String>,
    pub(super) frac_digits: Option<SubsecondDigits>,
    pub(super) zone_name: Option<String>,
}

impl Components {
    pub(super) fn read(options: &Options) -> JsResult<Self> {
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

    pub(super) fn has_date(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    pub(super) fn has_time(&self) -> bool {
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

pub(super) fn time_zone(options: &Options) -> JsResult<Tz> {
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
