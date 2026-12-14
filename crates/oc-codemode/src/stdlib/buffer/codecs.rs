//! The host Buffer's text codecs: encoding strings to bytes, decoding bytes to strings, and `inspect` output.

use super::Encoding;
use crate::stdlib::bytes::encode_base64;
use crate::value::JsStr;

/// A string's bytes in an encoding (`Buffer.from(string, encoding)`).
pub fn encode(units: &[u16], enc: Encoding) -> Vec<u8> {
    match enc {
        Encoding::Utf8 => utf8(units),
        Encoding::Latin1 | Encoding::Ascii => units.iter().map(|&u| u as u8).collect(),
        Encoding::Utf16le => units.iter().flat_map(|u| u.to_le_bytes()).collect(),
        Encoding::Hex => hex_decode(units, usize::MAX),
        Encoding::Base64 | Encoding::Base64Url => {
            let mut out = base64_decode(units);
            out.truncate(base64_decoded_size(units));
            out
        }
    }
}

/// UTF-8, a lone surrogate as U+FFFD.
fn utf8(units: &[u16]) -> Vec<u8> {
    String::from_utf16_lossy(units).into_bytes()
}

/// The UTF-8 length of each character, so writes can stop at a character boundary.
pub(super) fn utf8_chars(units: &[u16]) -> Vec<Vec<u8>> {
    char::decode_utf16(units.iter().copied())
        .map(|c| {
            let c = c.unwrap_or('\u{FFFD}');
            let mut buffer = [0u8; 4];
            c.encode_utf8(&mut buffer).as_bytes().to_vec()
        })
        .collect()
}

fn hex_digit(u: u16) -> Option<u8> {
    char::from_u32(u as u32)
        .and_then(|c| c.to_digit(16))
        .map(|d| d as u8)
}

/// Hex pairs up to the first that is not one (or `limit` bytes); an odd last digit is dropped.
pub(super) fn hex_decode(units: &[u16], limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for pair in units.as_chunks::<2>().0 {
        if out.len() >= limit {
            break;
        }
        match (hex_digit(pair[0]), hex_digit(pair[1])) {
            (Some(a), Some(b)) => out.push(a * 16 + b),
            _ => break,
        }
    }
    out
}

fn unbase64(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Node's forgiving base64 decoder (either alphabet): each character is read as its low byte, characters outside
/// the alphabet are skipped, and decoding stops at the first `=`.
fn base64_decode(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut group: [u8; 4] = [0; 4];
    let mut n = 0;
    for &u in units {
        let c = u as u8;
        let Some(d) = unbase64(c) else {
            if c == b'=' {
                break;
            }
            continue;
        };
        group[n] = d;
        n += 1;
        match n {
            2 => out.push((group[0] << 2) | (group[1] >> 4)),
            3 => out.push((group[1] << 4) | (group[2] >> 2)),
            4 => {
                out.push((group[2] << 6) | group[3]);
                n = 0;
            }
            _ => {}
        }
    }
    out
}

/// The byte length Node reserves for decoding base64 text.
fn base64_decoded_size(units: &[u16]) -> usize {
    let mut size = units.len();
    if size < 2 {
        return 0;
    }
    if units[size - 1] == b'=' as u16 {
        size -= 1;
        if units[size - 1] == b'=' as u16 {
            size -= 1;
        }
    }
    if size > 1 {
        (size / 4) * 3 + (size % 4).div_ceil(2)
    } else {
        0
    }
}

/// `Buffer.byteLength(string, encoding)`.
pub(super) fn byte_length(units: &[u16], enc: Encoding) -> usize {
    match enc {
        Encoding::Utf8 => utf8(units).len(),
        Encoding::Latin1 | Encoding::Ascii => units.len(),
        Encoding::Utf16le => units.len() * 2,
        Encoding::Hex => units.len() / 2,
        Encoding::Base64 | Encoding::Base64Url => base64_decoded_size(units),
    }
}

/// Bytes as text in an encoding (`buffer.toString(encoding)`).
pub fn decode(bytes: &[u8], enc: Encoding) -> JsStr {
    match enc {
        Encoding::Utf8 => JsStr::from(String::from_utf8_lossy(bytes).as_ref()),
        Encoding::Latin1 => JsStr::from_units(bytes.iter().map(|&b| b as u16).collect()),
        Encoding::Ascii => JsStr::from_units(bytes.iter().map(|&b| (b & 0x7f) as u16).collect()),
        Encoding::Utf16le => JsStr::from_units(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect(),
        ),
        Encoding::Hex => JsStr::from(
            bytes
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                .as_str(),
        ),
        Encoding::Base64 => JsStr::from(encode_base64(bytes).as_str()),
        Encoding::Base64Url => {
            let text: String = encode_base64(bytes)
                .chars()
                .filter(|&c| c != '=')
                .map(|c| match c {
                    '+' => '-',
                    '/' => '_',
                    c => c,
                })
                .collect();
            JsStr::from(text.as_str())
        }
    }
}

/// How `console.log` shows a Buffer: `<Buffer 68 69>`, at most 50 bytes.
pub fn inspect(bytes: &[u8]) -> String {
    let shown: Vec<String> = bytes.iter().take(50).map(|b| format!("{b:02x}")).collect();
    let more = if bytes.len() > 50 {
        format!(" ... {} more bytes", bytes.len() - 50)
    } else {
        String::new()
    };
    if shown.is_empty() {
        format!("<Buffer{more}>")
    } else {
        format!("<Buffer {}{more}>", shown.join(" "))
    }
}
