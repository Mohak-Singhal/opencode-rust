//! Time arithmetic for schedules: durations, relative times, cron and interval successors.

use serde_json::Value;

use super::{AutomationError, HOUR, time};
use crate::automation::record::kind;
use crate::automation::time::Zone;

pub(super) fn duration(value: &str) -> Result<f64, AutomationError> {
    match time::duration_millis(value) {
        None => Err(AutomationError::Invalid(format!(
            "Invalid duration: {value}"
        ))),
        Some(ms) if ms > 0.0 => Ok(ms),
        Some(_) => Err(AutomationError::Invalid(format!(
            "Duration must be positive: {value}"
        ))),
    }
}

/// Stored durations were validated on create.
pub(super) fn millis(value: &str) -> f64 {
    time::duration_millis(value).unwrap_or(f64::NAN)
}

/// `/^in\s+(.+)$/i`: the duration of a relative time.
pub(super) fn relative(input: &str) -> Option<&str> {
    let head = input.get(..2)?;
    if !head.eq_ignore_ascii_case("in") {
        return None;
    }
    let rest = &input[2..];
    let trimmed = rest.trim_start_matches(|c: char| {
        (c as u32) < 0x10000 && oc_codemode::number::is_js_whitespace(c as u16)
    });
    (trimmed.len() < rest.len()
        && !trimmed.is_empty()
        && !trimmed.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
    .then_some(trimmed)
}

pub(super) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        (c as u32) < 0x10000 && oc_codemode::number::is_js_whitespace(c as u16)
    })
}

/// `parseTime(raw, zone, now)`: `"in 10 minutes"`, an instant with an offset, or a wall-clock time in `zone`.
pub fn parse_time(raw: &str, zone: &Zone, now: i64) -> Option<i64> {
    let input = js_trim(raw);
    if let Some(delay) = relative(input) {
        return time::duration_millis(delay)
            .filter(|d| *d > 0.0)
            .map(|d| (now as f64 + d) as i64);
    }
    time::parse_at(input, zone)
}

/// `nextCron`: the first slot strictly after `now`, stepping past slots a fall-back repeats.
pub fn next_cron(cron: &time::Cron, now: i64) -> Option<i64> {
    let mut from = now;
    loop {
        let at = cron.next(from)?;
        if at > now {
            return Some(at);
        }
        from = at + HOUR;
    }
}

/// `following(row, now)`: the first slot strictly after `now`, or `None` for `at`. Missed slots are skipped, so
/// downtime runs once.
pub fn following(trigger: &Value, tz: &str, next_due_at: Option<i64>, now: i64) -> Option<i64> {
    match kind(trigger) {
        "every" => {
            // Keep the phase: skip every missed slot rather than running them in a burst.
            let every = millis(
                trigger
                    .get("every")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
            let due = next_due_at.unwrap_or(now) as f64;
            let next = due + (((now as f64 - due) / every).floor() + 1.0) * every;
            next.is_finite().then_some(next as i64)
        }
        "cron" => {
            let expr = trigger
                .get("cron")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let cron = time::cron_parse_tz(expr, tz).ok()?;
            next_cron(&cron, now)
        }
        _ => None,
    }
}

pub(super) fn finished(expires_at: Option<i64>, next: Option<i64>) -> bool {
    match next {
        None => true,
        Some(next) => expires_at.is_some_and(|e| next > e),
    }
}

pub(super) fn expired(expires_at: Option<i64>, now: i64) -> bool {
    expires_at.is_some_and(|e| now > e)
}
