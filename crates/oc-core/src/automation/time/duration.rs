//! Parsing interval durations into milliseconds.

use crate::automation::time::lexer::js_space;

// ---------------------------------------------------------------------------------------------------------------
// Durations
// ---------------------------------------------------------------------------------------------------------------

/// `Schema.decodeUnknownOption(Schema.DurationFromString)` then `Duration.toMillis`: `"90 seconds"`,
/// `"1.5 hours"`, `"-2 days"`, `"Infinity"`, …
pub fn duration_millis(value: &str) -> Option<f64> {
    match value {
        "Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    // /^(-?\d+(?:\.\d+)?)\s+(nanos?|micros?|millis?|seconds?|minutes?|hours?|days?|weeks?)$/
    let b = value.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    let number = &value[..i];
    let rest = &value[i..];
    let unit = rest.trim_start_matches(js_space);
    if unit.len() == rest.len() {
        return None;
    }
    let scale: i128 = match unit {
        "nano" | "nanos" => 1,
        "micro" | "micros" => 1_000,
        "milli" | "millis" => 1_000_000,
        "second" | "seconds" => 1_000_000_000,
        "minute" | "minutes" => 60_000_000_000,
        "hour" | "hours" => 3_600_000_000_000,
        "day" | "days" => 86_400_000_000_000,
        "week" | "weeks" => 604_800_000_000_000,
        _ => return None,
    };
    let nanos_to_millis = |nanos: i128| if nanos == 0 { 0.0 } else { nanos as f64 / 1e6 };
    if scale < 1_000_000 {
        return Some(match parse_nanos(number, scale) {
            Some(nanos) => nanos_to_millis(nanos),
            None => number.parse::<f64>().ok()? * scale as f64 / 1e6,
        });
    }
    let millis_scale = (scale / 1_000_000) as f64;
    let millis = number.parse::<f64>().ok()? * millis_scale;
    if !millis.is_finite() {
        return Some(millis);
    }
    let Some(nanos) = parse_nanos(number, scale) else {
        return Some(if millis == 0.0 { 0.0 } else { millis });
    };
    if millis.fract() == 0.0
        && millis.abs() < 1e38
        && (millis as i128).checked_mul(1_000_000) == Some(nanos)
    {
        return Some(if millis == 0.0 { 0.0 } else { millis });
    }
    Some(nanos_to_millis(nanos))
}

/// `parseNanos(input, scale)`: the exact nanoseconds, rounding a fraction half away from zero; `None` past i128.
pub(super) fn parse_nanos(input: &str, scale: i128) -> Option<i128> {
    let negative = input.starts_with('-');
    let unsigned = input.trim_start_matches('-');
    let Some((whole, fraction)) = unsigned.split_once('.') else {
        let value: i128 = unsigned.parse().ok()?;
        return value
            .checked_mul(scale)
            .map(|v| if negative { -v } else { v });
    };
    let fraction_scale = 10i128.checked_pow(fraction.len() as u32)?;
    let scaled = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(fraction_scale)?
        .checked_add(fraction.parse::<i128>().ok()?)?
        .checked_mul(scale)?;
    let rounded =
        scaled / fraction_scale + i128::from((scaled % fraction_scale) * 2 >= fraction_scale);
    Some(if negative { -rounded } else { rounded })
}
