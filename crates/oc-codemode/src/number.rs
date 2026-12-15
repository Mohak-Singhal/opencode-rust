//! ECMAScript number semantics: Number::toString, StringToNumber, parseInt/parseFloat, toFixed/toExponential/
//! toPrecision with exact decimal rounding, radix conversion, and the int32 conversions.

use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

/// Number::toString(x) (radix 10), exactly as ECMAScript specifies (shortest round-trip digits).
pub fn to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let mut buffer = ryu_js::Buffer::new();
    buffer.format(n).to_string()
}

/// ECMAScript WhiteSpace and LineTerminator code units (what `trim` and StringToNumber strip).
pub fn is_js_whitespace(c: u16) -> bool {
    matches!(
        c,
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

pub fn trim_units(units: &[u16]) -> &[u16] {
    let start = units
        .iter()
        .position(|&c| !is_js_whitespace(c))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|&c| !is_js_whitespace(c))
        .map(|i| i + 1)
        .unwrap_or(start);
    &units[start..end.max(start)]
}

fn ascii(units: &[u16]) -> Option<String> {
    if units.iter().all(|&c| c < 128) {
        Some(units.iter().map(|&c| c as u8 as char).collect())
    } else {
        None
    }
}

/// StringToNumber.
pub fn string_to_number(units: &[u16]) -> f64 {
    let trimmed = trim_units(units);
    if trimmed.is_empty() {
        return 0.0;
    }
    let Some(s) = ascii(trimmed) else {
        return f64::NAN;
    };
    let bytes = s.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            return parse_radix_digits(&s[2..], radix).unwrap_or(f64::NAN);
        }
    }
    match s.as_str() {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if !is_str_decimal_literal(&s) {
        return f64::NAN;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_radix_digits(s: &str, radix: u32) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let mut value = 0f64;
    let mut big: Option<BigUint> = None;
    for c in s.chars() {
        let d = c.to_digit(radix)?;
        match big.as_mut() {
            Some(b) => {
                *b = &*b * radix + d;
            }
            None => {
                value = value * radix as f64 + d as f64;
                if value >= 9007199254740992.0 {
                    big = Some(BigUint::zero());
                }
            }
        }
    }
    if big.is_some() {
        let mut b = BigUint::zero();
        for c in s.chars() {
            b = b * radix + c.to_digit(radix)?;
        }
        return Some(biguint_to_f64(&b));
    }
    Some(value)
}

/// Correctly rounded conversion of a big integer to f64.
pub fn biguint_to_f64(b: &BigUint) -> f64 {
    let text = b.to_str_radix(10);
    text.parse::<f64>().unwrap_or(f64::INFINITY)
}

/// StrUnsignedDecimalLiteral with optional sign: digits, optional fraction, optional exponent.
fn is_str_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - start;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fs = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - fs;
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let es = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            return false;
        }
    }
    i == b.len()
}

/// The longest prefix of `s` that is a StrDecimalLiteral (for parseFloat); returns its byte length.
fn decimal_prefix(s: &[u8]) -> usize {
    let mut i = 0;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        i += 1;
    }
    if s[i..].starts_with(b"Infinity") {
        return i + 8;
    }
    let start = i;
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - start;
    if i < s.len() && s[i] == b'.' {
        let dot = i;
        i += 1;
        let fs = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        digits += i - fs;
        if digits == 0 {
            return 0;
        }
        if i - fs == 0 && dot == start {
            return 0;
        }
    }
    if digits == 0 {
        return 0;
    }
    if i < s.len() && (s[i] == b'e' || s[i] == b'E') {
        let mut j = i + 1;
        if j < s.len() && (s[j] == b'+' || s[j] == b'-') {
            j += 1;
        }
        let es = j;
        while j < s.len() && s[j].is_ascii_digit() {
            j += 1;
        }
        if j > es {
            i = j;
        }
    }
    i
}

/// Global `parseFloat` on an already-converted string.
pub fn parse_float(units: &[u16]) -> f64 {
    let trimmed = {
        let start = units
            .iter()
            .position(|&c| !is_js_whitespace(c))
            .unwrap_or(units.len());
        &units[start..]
    };
    let prefix: Vec<u8> = trimmed
        .iter()
        .take_while(|&&c| c < 128)
        .map(|&c| c as u8)
        .collect();
    let len = decimal_prefix(&prefix);
    if len == 0 {
        return f64::NAN;
    }
    let text = std::str::from_utf8(&prefix[..len]).expect("the prefix is ASCII");
    match text {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => text.parse::<f64>().unwrap_or(f64::NAN),
    }
}

/// Global `parseInt(string, radix)` with `radix` already converted to a number.
pub fn parse_int(units: &[u16], radix: f64) -> f64 {
    let start = units
        .iter()
        .position(|&c| !is_js_whitespace(c))
        .unwrap_or(units.len());
    let mut s = &units[start..];
    let mut sign = 1.0;
    if let Some(&c) = s.first()
        && (c == b'-' as u16 || c == b'+' as u16)
    {
        if c == b'-' as u16 {
            sign = -1.0;
        }
        s = &s[1..];
    }
    let mut r = to_int32(radix);
    let mut strip_prefix = true;
    if r != 0 {
        if !(2..=36).contains(&r) {
            return f64::NAN;
        }
        if r != 16 {
            strip_prefix = false;
        }
    } else {
        r = 10;
    }
    if strip_prefix
        && s.len() >= 2
        && s[0] == b'0' as u16
        && (s[1] == b'x' as u16 || s[1] == b'X' as u16)
    {
        s = &s[2..];
        r = 16;
    }
    let digits: Vec<u32> = s
        .iter()
        .map_while(|&c| char::from_u32(c as u32).and_then(|ch| ch.to_digit(r as u32)))
        .collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    let value = if r == 10 {
        let text: String = digits
            .iter()
            .map(|d| char::from_digit(*d, 10).expect("digits were parsed in radix 10"))
            .collect();
        text.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        let mut v = 0f64;
        let mut exact = true;
        for &d in &digits {
            v = v * r as f64 + d as f64;
            if v >= 9007199254740992.0 {
                exact = false;
            }
        }
        if exact {
            v
        } else {
            let mut b = BigUint::zero();
            for &d in &digits {
                b = b * (r as u32) + d;
            }
            biguint_to_f64(&b)
        }
    };
    sign * value
}

/// ToInt32.
pub fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
}

/// ToUint32.
pub fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let t = n.trunc();
    let m = t.rem_euclid(4294967296.0);
    m as u32
}

/// ToIntegerOrInfinity on a number.
pub fn to_integer_or_infinity(n: f64) -> f64 {
    if n.is_nan() {
        0.0
    } else if n.is_infinite() {
        n
    } else {
        let t = n.trunc();
        if t == 0.0 { 0.0 } else { t }
    }
}

mod format;

pub use format::{to_exponential, to_fixed, to_locale_string, to_precision, to_radix_string};

pub fn big_to_f64(b: &BigUint) -> f64 {
    b.to_f64().unwrap_or(f64::INFINITY)
}

#[cfg(test)]
mod tests;
