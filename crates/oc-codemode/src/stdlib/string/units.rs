//! UTF-16 code-unit algorithms behind `String.prototype`: indexing, case mapping, trimming, padding, splitting, and
//! `replace` templates.

use unicode_normalization::UnicodeNormalization;

use crate::interp::limits::MAX_ARRAY_LENGTH;
use crate::number::to_integer_or_infinity;
use crate::stdlib::regexp::get_substitution;
use crate::value::{JsStr, Value};

/// A relative index (`slice`, `at`): negative counts from the end; clamped to `0..=len`.
pub(super) fn relative(n: f64, len: usize) -> usize {
    let length = len as f64;
    if n < 0.0 {
        (length + n).max(0.0) as usize
    } else {
        n.min(length) as usize
    }
}

/// An index clamped to `0..=len` (ToIntegerOrInfinity first).
pub(super) fn clamp(n: f64, len: usize) -> usize {
    to_integer_or_infinity(n).max(0.0).min(len as f64) as usize
}

/// StringIndexOf: the first occurrence of `needle` at or after `from`.
pub(super) fn index_of(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return if from <= hay.len() { Some(from) } else { None };
    }
    if needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

fn is_lead(u: u16) -> bool {
    (0xD800..0xDC00).contains(&u)
}

fn is_trail(u: u16) -> bool {
    (0xDC00..0xE000).contains(&u)
}

/// The code point at `i` (a lone surrogate is its own value) and its width in code units.
pub(super) fn code_point_at(units: &[u16], i: usize) -> (u32, usize) {
    let c = units[i];
    if is_lead(c) && i + 1 < units.len() && is_trail(units[i + 1]) {
        (
            0x10000 + (((c as u32) - 0xD800) << 10) + ((units[i + 1] as u32) - 0xDC00),
            2,
        )
    } else {
        (c as u32, 1)
    }
}

/// Splits UTF-16 into runs of well-formed text and lone surrogates.
pub(super) enum Run {
    Text(String),
    Lone(u16),
}

pub(super) fn runs(units: &[u16]) -> Vec<Run> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    while i < units.len() {
        let (cp, width) = code_point_at(units, i);
        match char::from_u32(cp) {
            Some(c) => text.push(c),
            None => {
                if !text.is_empty() {
                    out.push(Run::Text(std::mem::take(&mut text)));
                }
                out.push(Run::Lone(units[i]));
            }
        }
        i += width;
    }
    if !text.is_empty() {
        out.push(Run::Text(text));
    }
    out
}

/// Applies a text transformation to the well-formed runs, keeping lone surrogates as they are.
fn map_text(units: &[u16], f: impl Fn(&str) -> String) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    for run in runs(units) {
        match run {
            Run::Text(t) => out.extend(f(&t).encode_utf16()),
            Run::Lone(u) => out.push(u),
        }
    }
    out
}

pub(super) fn to_lower(units: &[u16]) -> Vec<u16> {
    if units.iter().all(|&u| u < 0x80) {
        return units
            .iter()
            .map(|&u| {
                if (b'A' as u16..=b'Z' as u16).contains(&u) {
                    u + 32
                } else {
                    u
                }
            })
            .collect();
    }
    map_text(units, |s| s.to_lowercase())
}

pub(super) fn to_upper(units: &[u16]) -> Vec<u16> {
    if units.iter().all(|&u| u < 0x80) {
        return units
            .iter()
            .map(|&u| {
                if (b'a' as u16..=b'z' as u16).contains(&u) {
                    u - 32
                } else {
                    u
                }
            })
            .collect();
    }
    map_text(units, |s| s.to_uppercase())
}

pub(super) fn is_well_formed(units: &[u16]) -> bool {
    let mut i = 0;
    while i < units.len() {
        let (cp, width) = code_point_at(units, i);
        if (0xD800..0xE000).contains(&cp) {
            return false;
        }
        i += width;
    }
    true
}

pub(super) fn to_well_formed(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let (cp, width) = code_point_at(units, i);
        if (0xD800..0xE000).contains(&cp) {
            out.push(0xFFFD);
        } else {
            out.extend_from_slice(&units[i..i + width]);
        }
        i += width;
    }
    out
}

pub(super) fn trim_start(units: &[u16]) -> &[u16] {
    let start = units
        .iter()
        .position(|&c| !crate::number::is_js_whitespace(c))
        .unwrap_or(units.len());
    &units[start..]
}

pub(super) fn trim_end(units: &[u16]) -> &[u16] {
    let end = units
        .iter()
        .rposition(|&c| !crate::number::is_js_whitespace(c))
        .map(|i| i + 1)
        .unwrap_or(0);
    &units[..end]
}

/// `padStart`/`padEnd` after the length checks.
pub(super) fn pad(
    units: &[u16],
    max_length: f64,
    filler: Option<&JsStr>,
    at_start: bool,
) -> Vec<u16> {
    let int_max = if max_length.is_nan() || max_length <= 0.0 {
        0.0
    } else {
        max_length.floor()
    };
    if int_max <= units.len() as f64 {
        return units.to_vec();
    }
    let fill: Vec<u16> = match filler {
        None => vec![b' ' as u16],
        Some(f) => f.units().to_vec(),
    };
    if fill.is_empty() {
        return units.to_vec();
    }
    let fill_len = int_max as usize - units.len();
    let mut padding: Vec<u16> = Vec::with_capacity(fill_len);
    while padding.len() < fill_len {
        let take = (fill_len - padding.len()).min(fill.len());
        padding.extend_from_slice(&fill[..take]);
    }
    let mut out = Vec::with_capacity(int_max as usize);
    if at_start {
        out.extend_from_slice(&padding);
        out.extend_from_slice(units);
    } else {
        out.extend_from_slice(units);
        out.extend_from_slice(&padding);
    }
    out
}

/// `String.prototype.split` with a string separator (`lim` already ToUint32).
pub(super) fn split_string(value: &JsStr, separator: &JsStr, lim: u32) -> Vec<Value> {
    let mut out = Vec::new();
    if lim == 0 {
        return out;
    }
    let s = value.units();
    let sep = separator.units();
    if sep.is_empty() {
        // Past the array limit the caller fails anyway; do not build more than that.
        let take = s.len().min(lim as usize).min(MAX_ARRAY_LENGTH + 1);
        return s[..take]
            .iter()
            .map(|&u| Value::String(JsStr::from_slice(&[u])))
            .collect();
    }
    if s.is_empty() {
        return vec![Value::String(value.clone())];
    }
    let mut p = 0;
    let mut q = index_of(s, sep, 0);
    while let Some(at) = q {
        out.push(Value::String(value.slice(p, at)));
        if out.len() as u32 == lim || out.len() > MAX_ARRAY_LENGTH {
            return out;
        }
        p = at + sep.len();
        q = index_of(s, sep, p);
    }
    out.push(Value::String(value.slice(p, s.len())));
    out
}

/// `replace`/`replaceAll` with a string pattern: the positions it replaces.
pub(super) fn string_positions(value: &[u16], search: &[u16], all: bool) -> Vec<usize> {
    let mut out = Vec::new();
    let advance = search.len().max(1);
    let mut position = index_of(value, search, 0);
    while let Some(p) = position {
        out.push(p);
        if !all {
            break;
        }
        position = index_of(value, search, p + advance);
    }
    out
}

/// `string.replace(search, template)` / `replaceAll` with a string pattern and a substitution template.
pub(super) fn replace_string_template(
    value: &JsStr,
    search: &JsStr,
    template: &JsStr,
    all: bool,
) -> JsStr {
    let units = value.units();
    let positions = string_positions(units, search.units(), all);
    if positions.is_empty() {
        return value.clone();
    }
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut end = 0;
    for p in positions {
        out.extend_from_slice(&units[end..p]);
        get_substitution(
            search.units(),
            units,
            p,
            &[],
            None,
            template.units(),
            &mut out,
        );
        end = p + search.len();
    }
    out.extend_from_slice(&units[end.min(units.len())..]);
    JsStr::from_units(out)
}

pub(super) fn normalize(units: &[u16], form: &str) -> Vec<u16> {
    map_text(units, |s| match form {
        "NFC" => s.nfc().collect(),
        "NFD" => s.nfd().collect(),
        "NFKC" => s.nfkc().collect(),
        _ => s.nfkd().collect(),
    })
}
