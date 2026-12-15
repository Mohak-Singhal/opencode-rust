//! Cron expressions: parsing segments and finding the next matching time in a zone.

use super::{Zone, zone_from_string};
use crate::automation::time::lexer::js_space;

mod search;

// ---------------------------------------------------------------------------------------------------------------
// Cron
// ---------------------------------------------------------------------------------------------------------------

/// `Cron.Cron`: the allowed values of each field (empty means every value), sorted.
#[derive(Clone, Debug, PartialEq)]
pub struct Cron {
    pub tz: Option<Zone>,
    pub seconds: Vec<u32>,
    pub minutes: Vec<u32>,
    pub hours: Vec<u32>,
    pub days: Vec<u32>,
    pub months: Vec<u32>,
    pub weekdays: Vec<u32>,
    pub and: bool,
    pub(super) first: Bounds,
    pub(super) next: Tables,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Bounds {
    pub(super) second: i64,
    pub(super) minute: i64,
    pub(super) hour: i64,
    pub(super) day: i64,
    /// 0-based.
    pub(super) month: i64,
    pub(super) weekday: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Tables {
    pub(super) second: Vec<Option<i64>>,
    pub(super) minute: Vec<Option<i64>>,
    pub(super) hour: Vec<Option<i64>>,
    pub(super) day: Vec<Option<i64>>,
    pub(super) month: Vec<Option<i64>>,
    pub(super) weekday: Vec<Option<i64>>,
}

/// `makeLookupTable(size, "next")`: the smallest value at or above each index.
pub(super) fn lookup_next(size: usize, values: &[u32]) -> Vec<Option<i64>> {
    (0..size)
        .map(|i| values.iter().find(|&&v| v as usize >= i).map(|&v| v as i64))
        .collect()
}

pub(super) struct Segment {
    pub(super) min: u32,
    pub(super) max: u32,
    pub(super) aliases: &'static [(&'static str, u32)],
    pub(super) weekday: bool,
}

pub(super) const MONTH_ALIASES: [(&str, u32); 12] = [
    ("jan", 1),
    ("feb", 2),
    ("mar", 3),
    ("apr", 4),
    ("may", 5),
    ("jun", 6),
    ("jul", 7),
    ("aug", 8),
    ("sep", 9),
    ("oct", 10),
    ("nov", 11),
    ("dec", 12),
];

pub(super) const WEEKDAY_ALIASES: [(&str, u32); 7] = [
    ("sun", 0),
    ("mon", 1),
    ("tue", 2),
    ("wed", 3),
    ("thu", 4),
    ("fri", 5),
    ("sat", 6),
];

/// A parsed number: `Number(field)` for `^\d+$` (or an alias), NaN otherwise.
pub(super) fn decimal(field: &str) -> f64 {
    if !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit()) {
        field.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

pub(super) fn alias_or_value(field: &str, aliases: &[(&str, u32)]) -> f64 {
    let lower = field.to_lowercase();
    match aliases.iter().find(|(name, _)| *name == lower) {
        Some((_, value)) => *value as f64,
        None => decimal(field),
    }
}

pub(super) fn split_step(input: &str) -> (&str, Option<f64>) {
    match input.find('/') {
        Some(i) => (&input[..i], Some(decimal(&input[i + 1..]))),
        None => (input, None),
    }
}

pub(super) fn integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

/// `parseSegment`: (values, wildcard) or the parse error message.
pub(super) fn parse_segment(input: &str, options: &Segment) -> Result<(Vec<u32>, bool), String> {
    let mut values: Vec<u32> = Vec::new();
    let fields: Vec<&str> = input.split(',').collect();
    let first = split_step(fields[0]);
    let wildcard = first.0 == "*";
    let collect = !(wildcard && (first.1.is_none() || first.1 == Some(1.0)));
    let (min, max) = (options.min as f64, options.max as f64);
    let mut add = |value: f64| {
        if collect {
            let value = value as u32;
            let value = if options.weekday && value == 7 {
                0
            } else {
                value
            };
            if !values.contains(&value) {
                values.push(value);
            }
        }
    };
    for (index, field) in fields.iter().enumerate() {
        let (raw, step) = if index == 0 { first } else { split_step(field) };
        if let Some(step) = step {
            if !integer(step) {
                return Err("Expected step value to be a positive integer".into());
            }
            if step < 1.0 {
                return Err("Expected step value to be greater than 0".into());
            }
            if step > max {
                return Err(format!(
                    "Expected step value to be less than or equal to {}",
                    options.max
                ));
            }
        }
        let by = step.unwrap_or(1.0);
        if raw == "*" {
            if index == 0 && (step.is_none() || step == Some(1.0)) {
                continue;
            }
            let mut i = min;
            while i <= max {
                add(i);
                i += by;
            }
            continue;
        }
        let (left, right) = match raw.find('-') {
            Some(i) => (
                alias_or_value(&raw[..i], options.aliases),
                Some(alias_or_value(&raw[i + 1..], options.aliases)),
            ),
            None => (alias_or_value(raw, options.aliases), None),
        };
        if !integer(left) {
            return Err("Expected a positive integer".into());
        }
        if left < min || left > max {
            return Err(format!(
                "Expected a value between {} and {}",
                options.min, options.max
            ));
        }
        match right {
            None => {
                let end = if step.is_none() { left } else { max };
                let mut i = left;
                while i <= end {
                    add(i);
                    i += by;
                }
            }
            Some(right) => {
                if !integer(right) {
                    return Err("Expected a positive integer".into());
                }
                if right < min || right > max {
                    return Err(format!(
                        "Expected a value between {} and {}",
                        options.min, options.max
                    ));
                }
                if left > right {
                    return Err("Invalid value range".into());
                }
                let mut i = left;
                while i <= right {
                    add(i);
                    i += by;
                }
            }
        }
    }
    values.sort_unstable();
    Ok((values, wildcard))
}

/// `Cron.parse(expression, zone)`: `Err` carries the `CronParseError` message.
pub fn cron_parse(expression: &str, zone: Option<&Zone>) -> Result<Cron, String> {
    parse_cron(expression, Ok(zone.cloned()))
}

/// `Cron.parse(expression, zoneString)` (as `Cron.parseUnsafe(row.when.cron, row.tz)` calls it): the zone goes
/// through [`zone_from_string`].
pub fn cron_parse_tz(expression: &str, zone: &str) -> Result<Cron, String> {
    parse_cron(expression, zone_from_string(zone).map(Some).ok_or(()))
}

pub(super) fn parse_cron(expression: &str, zone: Result<Option<Zone>, ()>) -> Result<Cron, String> {
    let mut segments: Vec<&str> = expression
        .trim_matches(js_space)
        .split(js_space)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() != 5 && segments.len() != 6 {
        return Err("Invalid number of segments in cron expression".into());
    }
    if segments.len() == 5 {
        segments.insert(0, "0");
    }
    let tz = zone.map_err(|_| "Invalid time zone in cron expression".to_string())?;
    let plain = |min, max| Segment {
        min,
        max,
        aliases: &[],
        weekday: false,
    };
    let seconds = parse_segment(segments[0], &plain(0, 59))?;
    let minutes = parse_segment(segments[1], &plain(0, 59))?;
    let hours = parse_segment(segments[2], &plain(0, 23))?;
    let days = parse_segment(segments[3], &plain(1, 31))?;
    let months = parse_segment(
        segments[4],
        &Segment {
            min: 1,
            max: 12,
            aliases: &MONTH_ALIASES,
            weekday: false,
        },
    )?;
    let weekdays = parse_segment(
        segments[5],
        &Segment {
            min: 0,
            max: 7,
            aliases: &WEEKDAY_ALIASES,
            weekday: true,
        },
    )?;
    let and = (days.1 || weekdays.1) && !days.0.is_empty() && !weekdays.0.is_empty();
    let first_or = |v: &[u32], d: i64| v.first().map(|&x| x as i64).unwrap_or(d);
    let first = Bounds {
        second: first_or(&seconds.0, 0),
        minute: first_or(&minutes.0, 0),
        hour: first_or(&hours.0, 0),
        day: first_or(&days.0, 1),
        month: first_or(&months.0, 1) - 1,
        weekday: first_or(&weekdays.0, 0),
    };
    let next = Tables {
        second: lookup_next(60, &seconds.0),
        minute: lookup_next(60, &minutes.0),
        hour: lookup_next(24, &hours.0),
        day: lookup_next(32, &days.0),
        month: lookup_next(13, &months.0),
        weekday: lookup_next(7, &weekdays.0),
    };
    Ok(Cron {
        tz,
        seconds: seconds.0,
        minutes: minutes.0,
        hours: hours.0,
        days: days.0,
        months: months.0,
        weekdays: weekdays.0,
        and,
        first,
        next,
    })
}
