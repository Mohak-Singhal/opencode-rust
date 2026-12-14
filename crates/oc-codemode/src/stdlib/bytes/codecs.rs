//! Base64 and hex codecs for `Uint8Array` (`toBase64`/`fromBase64`/`setFromBase64` and the hex forms), with their
//! option parsing.

use crate::interp::errors::{JsResult, type_error};
use crate::object::{Obj, get};
use crate::value::{PropKey, Value};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64.
pub fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(BASE64[(n >> 18) as usize & 63] as char);
        out.push(BASE64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            BASE64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_digit(c: u16) -> Option<u32> {
    match c {
        0x41..=0x5A => Some((c - 0x41) as u32),
        0x61..=0x7A => Some((c - 0x61 + 26) as u32),
        0x30..=0x39 => Some((c - 0x30 + 52) as u32),
        0x2B => Some(62),
        0x2F => Some(63),
        _ => None,
    }
}

fn is_ascii_whitespace(c: u16) -> bool {
    matches!(c, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

/// Decodes a partial or full chunk of base64 digits, discarding leftover bits.
fn decode_chunk(chunk: &[u32], out: &mut Vec<u8>) {
    let mut n: u32 = 0;
    for (i, &d) in chunk.iter().enumerate() {
        n |= d << (18 - 6 * i);
    }
    let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
    out.extend_from_slice(&bytes[..chunk.len().saturating_sub(1)]);
}

/// `Uint8Array.fromBase64` with the default options (base64 alphabet, "loose" last-chunk handling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Base64Alphabet {
    Standard,
    Url,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LastChunkHandling {
    Loose,
    Strict,
    StopBeforePartial,
}

pub(super) fn from_base64(
    units: &[u16],
    alphabet: Base64Alphabet,
    handling: LastChunkHandling,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk: Vec<u32> = Vec::with_capacity(4);
    let len = units.len();
    let mut i = 0;
    let skip = |mut i: usize| {
        while i < len && is_ascii_whitespace(units[i]) {
            i += 1;
        }
        i
    };
    loop {
        i = skip(i);
        if i == len {
            if !chunk.is_empty() {
                match handling {
                    LastChunkHandling::StopBeforePartial => return Some(out),
                    LastChunkHandling::Strict => return None,
                    LastChunkHandling::Loose => {
                        if chunk.len() == 1 {
                            return None;
                        }
                        decode_chunk(&chunk, &mut out);
                    }
                }
            }
            return Some(out);
        }
        let c = units[i];
        i += 1;
        if c == b'=' as u16 {
            if chunk.len() < 2 {
                return None;
            }
            i = skip(i);
            if chunk.len() == 2 {
                if i == len {
                    return None;
                }
                if units[i] == b'=' as u16 {
                    i = skip(i + 1);
                }
            }
            if i < len {
                return None;
            }
            if handling == LastChunkHandling::Strict
                && ((chunk.len() == 2 && chunk[1] & 0x0f != 0)
                    || (chunk.len() == 3 && chunk[2] & 0x03 != 0))
            {
                return None;
            }
            decode_chunk(&chunk, &mut out);
            return Some(out);
        }
        let digit = match (alphabet, c) {
            (Base64Alphabet::Url, 0x2d) => Some(62),
            (Base64Alphabet::Url, 0x5f) => Some(63),
            _ => base64_digit(c),
        }?;
        chunk.push(digit);
        if chunk.len() == 4 {
            decode_chunk(&chunk, &mut out);
            chunk.clear();
        }
    }
}

pub(super) fn encode_base64_options(
    bytes: &[u8],
    alphabet: Base64Alphabet,
    omit_padding: bool,
) -> String {
    let mut out = encode_base64(bytes);
    if alphabet == Base64Alphabet::Url {
        out = out.replace('+', "-").replace('/', "_");
    }
    if omit_padding {
        while out.ends_with('=') {
            out.pop();
        }
    }
    out
}

pub(super) fn base64_options(value: &Value, method: &str) -> JsResult<Option<Obj>> {
    match value {
        Value::Undefined => Ok(None),
        Value::Object(o) => Ok(Some(o.clone())),
        _ => Err(type_error(format!(
            "{method} requires that options be an object."
        ))),
    }
}

pub(super) fn option_text(
    options: Option<&Obj>,
    key: &str,
    allowed: &'static [&'static str],
    method: &str,
) -> JsResult<&'static str> {
    let value = match options {
        Some(options) => get(options, &PropKey::str(key))?,
        None => Value::Undefined,
    };
    if value.is_undefined() {
        return Ok(allowed[0]);
    }
    let Value::String(value) = value else {
        return Err(type_error(format!(
            "{method} requires that {key} be {}.",
            allowed
                .iter()
                .map(|v| format!("\"{v}\""))
                .collect::<Vec<_>>()
                .join(" or ")
        )));
    };
    allowed
        .iter()
        .copied()
        .find(|allowed| *allowed == value.to_rust())
        .ok_or_else(|| {
            type_error(format!(
                "{method} requires that {key} be {}.",
                allowed
                    .iter()
                    .map(|v| format!("\"{v}\""))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ))
        })
}

pub(super) fn from_hex(units: &[u16]) -> Option<Vec<u8>> {
    if !units.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u16| char::from_u32(c as u32).and_then(|c| c.to_digit(16));
    units
        .chunks(2)
        .map(|p| Some((digit(p[0])? * 16 + digit(p[1])?) as u8))
        .collect()
}

pub(super) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
