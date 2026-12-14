//! `Date.parse(string)` as upstream's runtime (Bun) evaluates it: the ES date-time string format
//! first, then the lenient legacy format (V8's `DateParser`, which JavaScriptCore in Bun matches for
//! the inputs checked in the tests). Used where upstream parses free-form strings such as Copilot
//! model versions (`core/src/github-copilot/models.ts`), so release dates (and model ordering) agree.
//!
//! Strings without a time zone in the legacy format, and ES date-time forms without an offset, are
//! local time, as in JavaScript.

mod fields;
mod scanner;

use fields::parse_fields;

/// `MakeDay` (ES 21.4.1.28) for integral inputs.
fn make_day(year: i64, month: i64, date: i64) -> f64 {
    let ym = year as f64 + (month as f64 / 12.0).floor();
    let mn = month.rem_euclid(12) as u32;
    let Some(first) = chrono::NaiveDate::from_ymd_opt(ym as i32, mn + 1, 1) else {
        return f64::NAN;
    };
    let days = (first
        - chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("1970-01-01 is a valid date"))
    .num_days() as f64;
    days + date as f64 - 1.0
}

/// Local wall-clock milliseconds → UTC milliseconds (`LocalTime` inverse).
fn local_to_utc(local_ms: f64) -> f64 {
    use chrono::{Local, TimeZone};
    let secs = (local_ms / 1000.0).floor();
    let nanos = ((local_ms - secs * 1000.0) * 1_000_000.0) as u32;
    let Some(naive) = chrono::DateTime::from_timestamp(secs as i64, nanos).map(|d| d.naive_utc())
    else {
        return f64::NAN;
    };
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => {
            d.timestamp_millis() as f64
        }
        chrono::LocalResult::None => {
            // Skipped wall-clock time (DST gap): use the offset in effect just before it.
            let before = naive - chrono::Duration::hours(1);
            match Local.from_local_datetime(&before) {
                chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => {
                    d.timestamp_millis() as f64 + 3_600_000.0
                }
                chrono::LocalResult::None => f64::NAN,
            }
        }
    }
}

/// `Date.parse(text)`: epoch milliseconds, `None` for `NaN`.
pub fn parse(text: &str) -> Option<f64> {
    parse_with(text, local_to_utc)
}

fn parse_with(text: &str, local_to_utc: fn(f64) -> f64) -> Option<f64> {
    const MAX_TIME_MS: f64 = 8.64e15;
    let (year, month, day, [h, m, s, ms], offset) = parse_fields(text)?;
    let date = make_day(year, month, day) * 86_400_000.0
        + (h * 3_600_000 + m * 60_000 + s * 1000 + ms) as f64;
    let value = match offset {
        None => {
            if date.abs() > MAX_TIME_MS + 864_000_000.0 {
                return None;
            }
            local_to_utc(date)
        }
        Some(seconds) => date - seconds as f64 * 1000.0,
    };
    (value.is_finite() && value.abs() <= MAX_TIME_MS).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(local: f64) -> f64 {
        local
    }

    /// Values Bun 1.4.2 returns with `TZ=UTC` for strings without an explicit zone.
    #[test]
    fn matches_bun() {
        let cases: &[(&str, Option<f64>)] = &[
            ("grok-4.6", Some(986515200000.0)),
            ("gpt-5-mini", None),
            ("2025-10-01", Some(1759276800000.0)),
            ("claude-sonnet-4.6", Some(986515200000.0)),
            ("gpt-4o-2024-11-20", None),
            ("4.6", Some(986515200000.0)),
            ("2025", Some(1735689600000.0)),
            ("2025-10", Some(1759276800000.0)),
            ("2025-10-01T00:00:00", Some(1759276800000.0)),
            ("2025-10-01T00:00:00Z", Some(1759276800000.0)),
            ("10/01/2025", Some(1759276800000.0)),
            ("Oct 1 2025", Some(1759276800000.0)),
            ("x 2025", Some(1735689600000.0)),
            ("1", Some(978307200000.0)),
            ("12", Some(1007164800000.0)),
            ("gemini-3.5-flash", None),
            ("o3-mini", None),
            ("v1", None),
            ("2026-03-05-preview", None),
            ("2025-10-01 12:00", Some(1759320000000.0)),
            ("gpt-4.1", Some(986083200000.0)),
            ("claude-3.5", Some(983750400000.0)),
            ("a 1", Some(978307200000.0)),
            ("001", Some(978307200000.0)),
        ];
        for (text, expected) in cases {
            assert_eq!(parse_with(text, utc), *expected, "{text}");
        }
    }

    /// Differential check against a corpus of `<json string>\t<Date.parse result or NaN>` lines
    /// produced by Bun with `TZ=UTC` (`OPENCODE_RS_JS_DATE_CORPUS=<file> cargo test -p oc-ai js_date -- --ignored`).
    #[test]
    #[ignore]
    fn corpus() {
        let Ok(path) = std::env::var("OPENCODE_RS_JS_DATE_CORPUS") else {
            return;
        };
        let text = std::fs::read_to_string(path).unwrap();
        let mut failures = vec![];
        for line in text.lines() {
            let (input, expected) = line.split_once('\t').unwrap();
            let input: String = serde_json::from_str(input).unwrap();
            let expected = if expected == "NaN" {
                None
            } else {
                Some(expected.parse::<f64>().unwrap())
            };
            let actual = parse_with(&input, utc);
            if actual != expected {
                failures.push(format!("{input:?}: expected {expected:?}, got {actual:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} mismatches:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
