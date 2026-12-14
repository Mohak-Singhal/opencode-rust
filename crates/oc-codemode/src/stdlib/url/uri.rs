//! The URI helpers (`encodeURI`, `decodeURI`, and the component variants): ECMAScript Encode/Decode over UTF-16
//! code units.

use crate::interp::Rt;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::uri_error;
use crate::interp::function::{NResult, arg, fn_};
use crate::value::{JsStr, Value};

// ---------------------------------------------------------------------------------------------------------------
// URI helpers (ECMAScript Encode/Decode over UTF-16 code units)

const URI_RESERVED: &[u8] = b";/?:@&=+$,";
const URI_MARK: &[u8] = b"-_.!~*'()";

fn is_unreserved(c: u16) -> bool {
    c < 128 && {
        let b = c as u8;
        b.is_ascii_alphanumeric() || URI_MARK.contains(&b)
    }
}

fn encode(units: &[u16], keep: impl Fn(u16) -> bool) -> Result<JsStr, &'static str> {
    const MESSAGE: &str = "String contained an illegal UTF-16 sequence.";
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut k = 0;
    while k < units.len() {
        let c = units[k];
        if keep(c) {
            out.push(c);
            k += 1;
            continue;
        }
        let code_point = if (0xDC00..=0xDFFF).contains(&c) {
            return Err(MESSAGE);
        } else if (0xD800..=0xDBFF).contains(&c) {
            match units.get(k + 1) {
                Some(&low) if (0xDC00..=0xDFFF).contains(&low) => {
                    k += 1;
                    0x10000 + (((c as u32) - 0xD800) << 10) + ((low as u32) - 0xDC00)
                }
                _ => return Err(MESSAGE),
            }
        } else {
            c as u32
        };
        let ch = char::from_u32(code_point).ok_or(MESSAGE)?;
        let mut buffer = [0u8; 4];
        for byte in ch.encode_utf8(&mut buffer).bytes() {
            for unit in format!("%{byte:02X}").encode_utf16() {
                out.push(unit);
            }
        }
        k += 1;
    }
    Ok(JsStr::from_units(out))
}

fn hex_value(c: u16) -> Option<u8> {
    match c {
        0x30..=0x39 => Some((c - 0x30) as u8),
        0x41..=0x46 => Some((c - 0x41 + 10) as u8),
        0x61..=0x66 => Some((c - 0x61 + 10) as u8),
        _ => None,
    }
}

fn decode(units: &[u16], reserved: &[u8]) -> Result<JsStr, &'static str> {
    const MESSAGE: &str = "URI error";
    let len = units.len();
    let byte_at = |k: usize| -> Result<u8, &'static str> {
        // `k` indexes a '%'; the two hex digits follow it.
        if k + 2 >= len {
            return Err(MESSAGE);
        }
        match (hex_value(units[k + 1]), hex_value(units[k + 2])) {
            (Some(h), Some(l)) => Ok(h * 16 + l),
            _ => Err(MESSAGE),
        }
    };
    let mut out: Vec<u16> = Vec::with_capacity(len);
    let mut k = 0;
    while k < len {
        let c = units[k];
        if c != b'%' as u16 {
            out.push(c);
            k += 1;
            continue;
        }
        let start = k;
        let b = byte_at(k)?;
        k += 2;
        if b < 0x80 {
            if reserved.contains(&b) {
                out.extend_from_slice(&units[start..=k]);
            } else {
                out.push(b as u16);
            }
        } else {
            let n = b.leading_ones() as usize;
            if n == 1 || n > 4 {
                return Err(MESSAGE);
            }
            let mut octets = vec![b];
            if k + 3 * (n - 1) >= len {
                return Err(MESSAGE);
            }
            for _ in 1..n {
                k += 1;
                if units[k] != b'%' as u16 {
                    return Err(MESSAGE);
                }
                let next = byte_at(k)?;
                if next & 0xC0 != 0x80 {
                    return Err(MESSAGE);
                }
                k += 2;
                octets.push(next);
            }
            let text = std::str::from_utf8(&octets).map_err(|_| MESSAGE)?;
            out.extend(text.encode_utf16());
        }
        k += 1;
    }
    Ok(JsStr::from_units(out))
}

fn run_uri(name: &str, units: &[u16]) -> Result<JsStr, &'static str> {
    match name {
        "encodeURI" => encode(units, |c| {
            is_unreserved(c) || (c < 128 && (URI_RESERVED.contains(&(c as u8)) || c == b'#' as u16))
        }),
        "encodeURIComponent" => encode(units, is_unreserved),
        "decodeURI" => decode(units, b";/?:@&=+$,#"),
        _ => decode(units, b""),
    }
}

pub fn uri_global(rt: &Rt, name: &str) -> Value {
    let label = name.to_string();
    Value::Object(fn_(&rt.builtins.function, name, 1, move |_, _, _, args| {
        let value = coerce_to_string(&arg(&args, 0));
        match run_uri(&label, value.units()) {
            Ok(s) => NResult::ok(Value::String(s)),
            Err(message) => NResult::err(uri_error(format!(
                "{label} received malformed URI data: {message}"
            ))),
        }
    }))
}
