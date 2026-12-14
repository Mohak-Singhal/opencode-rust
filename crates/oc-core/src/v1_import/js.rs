//! JavaScript-compatible helpers: `JSON.stringify` and number formatting, base64 and URI decoding.

use serde_json::{Map, Value};

use crate::v1_import::transform::{Msg, get_bool, get_str, ptype};

pub(super) fn serialize_recent<'a>(
    messages: &[Msg],
    owned_of: &dyn Fn(&str) -> &'a Vec<&'a Map<String, Value>>,
) -> String {
    let mut out: Vec<String> = Vec::new();
    for m in messages {
        let owned = owned_of(&m.row.id);
        if m.role() == "user" {
            let text = owned
                .iter()
                .filter(|p| ptype(p) == "text" && !get_bool(p, "ignored"))
                .map(|p| get_str(p, "text").unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n\n");
            out.push(format!("[User]: {text}"));
            continue;
        }
        for p in owned {
            match ptype(p) {
                "text" => out.push(format!("[Assistant]: {}", get_str(p, "text").unwrap_or(""))),
                "reasoning" if !get_str(p, "text").unwrap_or("").is_empty() => out.push(format!(
                    "[Assistant reasoning]: {}",
                    get_str(p, "text").unwrap_or("")
                )),
                _ => {}
            }
        }
    }
    out.join("\n\n")
}

/// Node/Bun `Buffer.from(s, "base64")`: both alphabets, whitespace and other characters skipped, stops at `=`.
pub(super) fn node_base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// `decodeURIComponent`; `Err("URI error")` where JS throws a `URIError`.
pub(super) fn decode_uri_component(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).ok_or("URI error")?;
            let hex = std::str::from_utf8(hex).map_err(|_| "URI error")?;
            let b = u8::from_str_radix(hex, 16).map_err(|_| "URI error")?;
            if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("URI error".into());
            }
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "URI error".into())
}

// ---------------------------------------------------------------------------------------------------------------
// JSON.stringify
// ---------------------------------------------------------------------------------------------------------------

/// `JSON.stringify(value)` of a value produced by `JSON.parse`: JS number formatting and JS property order
/// (array-index keys first, ascending; then insertion order).
pub fn js_stringify(v: &Value) -> String {
    let mut out = String::new();
    write_js(v, &mut out);
    out
}

pub(super) fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n < u32::MAX as u64 {
        Some(n as u32)
    } else {
        None
    }
}

pub(super) fn write_js(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number(n)),
        Value::String(s) => out.push_str(
            &serde_json::to_string(s)
                .expect("serializing a plain derived type to JSON cannot fail"),
        ),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js(item, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            let mut indexed: Vec<(u32, &String, &Value)> = o
                .iter()
                .filter_map(|(k, v)| array_index(k).map(|i| (i, k, v)))
                .collect();
            indexed.sort_by_key(|(i, _, _)| *i);
            let rest = o.iter().filter(|(k, _)| array_index(k).is_none());
            out.push('{');
            let mut first = true;
            for (k, v) in indexed.into_iter().map(|(_, k, v)| (k, v)).chain(rest) {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(
                    &serde_json::to_string(k)
                        .expect("serializing a plain derived type to JSON cannot fail"),
                );
                out.push(':');
                write_js(v, out);
            }
            out.push('}');
        }
    }
}

/// `Number.prototype.toString()` of a parsed JSON number (as JSON.stringify prints it).
pub fn js_number(n: &serde_json::Number) -> String {
    let f = if let Some(i) = n.as_i64() {
        if i.unsigned_abs() <= 9_007_199_254_740_992 {
            return i.to_string();
        }
        i as f64
    } else if let Some(u) = n.as_u64() {
        u as f64
    } else {
        n.as_f64().unwrap_or(f64::NAN)
    };
    js_f64(f)
}

pub fn js_f64(f: f64) -> String {
    if !f.is_finite() {
        return "null".into();
    }
    if f == 0.0 {
        return "0".into();
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci
        .split_once('e')
        .expect("`{:e}` output always contains an `e`");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exp: i32 = exp.parse().expect("`{:e}` exponent is a valid integer");
    let k = digits.len() as i32;
    let n = exp + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e >= 0 { "+" } else { "-" };
        if k == 1 {
            format!("{digits}e{sign}{}", e.abs())
        } else {
            format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    if f < 0.0 { format!("-{body}") } else { body }
}
