//! ECMAScript number formatting: toFixed/toExponential/toPrecision with
//! exact decimal rounding, radix conversion, and locale grouping (split
//! from `number` for size).

use num_bigint::BigUint;
use num_traits::{One, ToPrimitive, Zero};

use super::to_string;

/// Decomposes a finite positive double into `mantissa * 2^exponent`.
fn decompose(x: f64) -> (u64, i32) {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp - 1075)
    }
}

/// round-half-up(x * 10^k) for finite x >= 0 as a big integer (k may be negative).
fn scaled_round(x: f64, k: i32) -> BigUint {
    let (m, e) = decompose(x);
    let mut num = BigUint::from(m);
    let mut den = BigUint::one();
    if e >= 0 {
        num <<= e as usize;
    } else {
        den <<= (-e) as usize;
    }
    if k >= 0 {
        num *= BigUint::from(10u32).pow(k as u32);
    } else {
        den *= BigUint::from(10u32).pow((-k) as u32);
    }
    // floor((2*num + den) / (2*den))
    let two = BigUint::from(2u32);
    (&num * &two + &den) / (&den * &two)
}

/// Number.prototype.toFixed with digits already validated (0..=100).
pub fn to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.abs() >= 1e21 || x.is_infinite() {
        return to_string(x);
    }
    let negative = x < 0.0;
    let x = x.abs();
    let n = scaled_round(x, digits as i32);
    let mut m = if n.is_zero() {
        "0".to_string()
    } else {
        n.to_str_radix(10)
    };
    if digits != 0 {
        if m.len() <= digits {
            m = format!("{}{}", "0".repeat(digits + 1 - m.len()), m);
        }
        let split = m.len() - digits;
        m = format!("{}.{}", &m[..split], &m[split..]);
    }
    if negative { format!("-{m}") } else { m }
}

/// Exact decimal digits of x (finite, > 0) rounded half-up to `precision` significant digits; returns
/// (digits, exponent e) with value ≈ digits * 10^(e - precision + 1).
fn significant(x: f64, precision: usize) -> (String, i32) {
    // Estimate e = floor(log10(x)).
    let mut e = x.log10().floor() as i32;
    loop {
        let n = scaled_round(x, precision as i32 - 1 - e);
        let s = n.to_str_radix(10);
        if s.len() > precision {
            e += 1;
            continue;
        }
        if s.len() < precision {
            e -= 1;
            continue;
        }
        return (s, e);
    }
}

/// Number.prototype.toExponential; `digits` None means "as many as necessary".
pub fn to_exponential(x: f64, digits: Option<usize>) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return to_string(x);
    }
    let negative = x < 0.0;
    let x = x.abs();
    let (m, e) = if x == 0.0 {
        let f = digits.unwrap_or(0);
        ("0".repeat(f + 1), 0)
    } else {
        match digits {
            Some(f) => significant(x, f + 1),
            None => shortest_digits(x),
        }
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&m[..1]);
    if m.len() > 1 {
        out.push('.');
        out.push_str(&m[1..]);
    }
    out.push('e');
    out.push(if e >= 0 { '+' } else { '-' });
    out.push_str(&e.abs().to_string());
    out
}

/// Shortest round-trip digits and exponent of a finite positive double, with ECMAScript's tie-breaking (the digits
/// Number::toString prints; Rust's `{:e}` breaks ties differently).
fn shortest_digits(x: f64) -> (String, i32) {
    let mut buffer = ryu_js::Buffer::new();
    let text = buffer.format(x);
    let (mantissa, exp) = match text.split_once('e') {
        Some((m, e)) => (
            m,
            e.parse::<i32>()
                .expect("ryu_js exponents are small integers"),
        ),
        None => (text, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int_part}{frac_part}");
    let significant = all.trim_start_matches('0');
    let leading = (all.len() - significant.len()) as i32;
    let digits = significant.trim_end_matches('0');
    if digits.is_empty() {
        return ("0".into(), 0);
    }
    (
        digits.to_string(),
        int_part.len() as i32 - 1 - leading + exp,
    )
}

/// Number.prototype.toPrecision with precision validated (1..=100).
pub fn to_precision(x: f64, precision: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return to_string(x);
    }
    let negative = x < 0.0;
    let x = x.abs();
    let (m, e) = if x == 0.0 {
        ("0".repeat(precision), 0)
    } else {
        significant(x, precision)
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if x != 0.0 && (e < -6 || e >= precision as i32) {
        out.push_str(&m[..1]);
        if precision > 1 {
            out.push('.');
            out.push_str(&m[1..]);
        }
        out.push('e');
        out.push(if e >= 0 { '+' } else { '-' });
        out.push_str(&e.abs().to_string());
        return out;
    }
    if e == precision as i32 - 1 {
        out.push_str(&m);
        return out;
    }
    if e >= 0 {
        let split = (e + 1) as usize;
        out.push_str(&m[..split]);
        out.push('.');
        out.push_str(&m[split..]);
    } else {
        out.push_str("0.");
        out.push_str(&"0".repeat((-(e + 1)) as usize));
        out.push_str(&m);
    }
    out
}

/// Number.prototype.toString(radix) for radix != 10, as JavaScriptCore prints it: the integer part exactly, then
/// fraction digits generated with exact arithmetic until the remainder is within half an ulp of the neighbouring
/// doubles, rounding the last digit to nearest (ties to the even number; in odd radixes parity is the digit sum).
pub fn to_radix_string(value: f64, radix: u32) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if value == 0.0 {
        return "0".into();
    }
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    // Every finite double is an integer multiple of 2^-1074; scale by 2^K so fractions and half-ulps are integers.
    const K: usize = 1076;
    let exact = |x: f64| -> BigUint {
        let (m, e) = decompose(x);
        BigUint::from(m) << ((e + K as i32) as usize)
    };
    let negative = value < 0.0;
    let value = value.abs();
    let integer = value.floor();
    let mut int_big = if integer == 0.0 {
        BigUint::zero()
    } else {
        exact(integer) >> K
    };
    let one = BigUint::one() << K;
    let half = BigUint::one() << (K - 1);
    let mask = &one - 1u32;
    let mut fraction = exact(value) - exact(integer);
    let mut half_next = (exact(next_up(value)) - exact(value)) >> 1usize;
    let mut half_last = (exact(value) - exact(f64::from_bits(value.to_bits() - 1))) >> 1usize;
    let mut digits: Vec<u8> = Vec::new();
    if !fraction.is_zero() {
        // In an odd radix a number's parity is the parity of its digit sum.
        let mut odd = false;
        if radix & 1 == 1 {
            for c in int_big.to_str_radix(radix).bytes() {
                odd ^= ((c as char)
                    .to_digit(36)
                    .expect("to_str_radix emits base-36 digits")
                    & 1)
                    == 1;
            }
        }
        loop {
            fraction *= radix;
            half_next *= radix;
            half_last *= radix;
            let digit = (&fraction >> K).to_u32().unwrap_or(0);
            fraction &= &mask;
            digits.push(digit as u8);
            let is_odd = if radix & 1 == 1 {
                odd ^= digit & 1 == 1;
                odd
            } else {
                digit & 1 == 1
            };
            if (fraction > half || (fraction == half && is_odd)) && &fraction + &half_next > one {
                // Round up, propagating the carry into the integer part.
                loop {
                    match digits.pop() {
                        None => {
                            int_big += 1u32;
                            break;
                        }
                        Some(d) if (d as u32) + 1 < radix => {
                            digits.push(d + 1);
                            break;
                        }
                        Some(_) => {}
                    }
                }
                break;
            }
            if fraction < half_last {
                break;
            }
        }
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&int_big.to_str_radix(radix));
    if !digits.is_empty() {
        out.push('.');
        out.extend(digits.iter().map(|&d| CHARS[d as usize] as char));
    }
    out
}

fn next_up(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x == 0.0 {
        return f64::from_bits(1);
    }
    let bits = x.to_bits();
    if x > 0.0 {
        f64::from_bits(bits + 1)
    } else {
        f64::from_bits(bits - 1)
    }
}

/// en-US `toLocaleString` for numbers: grouping with commas, at most 3 fraction digits (ICU's default half-expand
/// rounding applied to the shortest decimal digits).
pub fn to_locale_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "∞".into() } else { "-∞".into() };
    }
    let negative = x < 0.0 || (x == 0.0 && x.is_sign_negative());
    let fixed = round_fraction_half_expand(x.abs(), 3);
    let (int_part, frac_part) = match fixed.split_once('.') {
        Some((i, f)) => (i.to_string(), f.trim_end_matches('0').to_string()),
        None => (fixed.clone(), String::new()),
    };
    let mut grouped = String::new();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&grouped);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(&frac_part);
    }
    out
}

/// Rounds the shortest decimal representation of `x` to `digits` fraction digits, ties away from zero.
fn round_fraction_half_expand(x: f64, digits: usize) -> String {
    let (m, e) = if x == 0.0 {
        ("0".to_string(), 0)
    } else {
        shortest_digits(x)
    };
    // value = 0.m * 10^(e+1)
    let point = e + 1; // digits before the decimal point
    let mut all: Vec<u8> = m.bytes().map(|b| b - b'0').collect();
    let mut int_len = point;
    if int_len <= 0 {
        let pad = (-int_len) as usize;
        let mut v = vec![0u8; pad];
        v.extend(all);
        all = v;
        int_len = 0;
    }
    let int_len = int_len as usize;
    while all.len() < int_len + digits {
        all.push(0);
    }
    let keep = int_len + digits;
    let rest = &all[keep..];
    let mut kept: Vec<u8> = all[..keep].to_vec();
    let round_up = rest.first().is_some_and(|&d| d >= 5);
    let mut int_len = int_len;
    if round_up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                int_len += 1;
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    let int_digits: String = if int_len == 0 {
        "0".into()
    } else {
        let s: String = kept[..int_len].iter().map(|d| (b'0' + d) as char).collect();
        let t = s.trim_start_matches('0');
        if t.is_empty() {
            "0".into()
        } else {
            t.to_string()
        }
    };
    let frac: String = kept[int_len..].iter().map(|d| (b'0' + d) as char).collect();
    if frac.is_empty() {
        int_digits
    } else {
        format!("{int_digits}.{frac}")
    }
}
