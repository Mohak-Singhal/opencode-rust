//! The small PDF object reader behind [`super::needs_password`] (`core/src/pdf.ts` `parse`, `lastValue`,
//! `encryptDictionary`). It works on raw bytes, which upstream reads as latin1 text.

use std::collections::HashMap;

pub(super) type Dict = HashMap<String, Value>;

/// A PDF object. Names keep their slash; anything the reader does not know is `Unknown`.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Name(String),
    Number(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    Dict(Dict),
    Array(Vec<Value>),
    Ref { id: u64, generation: u64 },
    Unknown,
}

type Parsed = Option<(Value, usize)>;

/// PDF whitespace as `skip` sees it.
fn pdf_space(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

/// JavaScript `\s` over latin1 text.
fn js_space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ' | 0xa0)
}

/// A token ends at whitespace or a delimiter.
fn delimiter(byte: u8) -> bool {
    pdf_space(byte) || b"()<>[]{}/%".contains(&byte)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| *b as char).collect()
}

/// The newest trailer's `/Encrypt` entry, either the dictionary itself or a reference to its object. The encryption
/// dictionary is never in an object stream, so the object is found as plain text.
pub(super) fn encrypt_dictionary(text: &[u8]) -> Option<Dict> {
    match last_value(text, "Encrypt", None)? {
        Value::Dict(dict) => Some(dict),
        Value::Ref { id, generation } => {
            let start = last_object_header(text, id, generation)?;
            match parse(text, start)?.0 {
                Value::Dict(dict) => Some(dict),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The end of the last `(?<![0-9])ID\s+GEN\s+obj(?![A-Za-z0-9])` match.
fn last_object_header(text: &[u8], id: u64, generation: u64) -> Option<usize> {
    let id = id.to_string();
    (0..text.len())
        .rev()
        .filter(|&at| at == 0 || !text[at - 1].is_ascii_digit())
        .find_map(|at| object_header_at(text, at, id.as_bytes(), generation))
}

fn object_header_at(text: &[u8], at: usize, id: &[u8], generation: u64) -> Option<usize> {
    let mut cursor = expect(text, at, id)?;
    cursor = spaces(text, cursor)?;
    cursor = expect(text, cursor, generation.to_string().as_bytes())?;
    cursor = spaces(text, cursor)?;
    cursor = expect(text, cursor, b"obj")?;
    match text.get(cursor) {
        Some(next) if next.is_ascii_alphanumeric() => None,
        _ => Some(cursor),
    }
}

fn expect(text: &[u8], at: usize, literal: &[u8]) -> Option<usize> {
    text.get(at..at + literal.len())
        .filter(|slice| *slice == literal)
        .map(|_| at + literal.len())
}

/// One or more `\s`.
fn spaces(text: &[u8], at: usize) -> Option<usize> {
    let count = text[at.min(text.len())..]
        .iter()
        .take_while(|b| js_space(**b))
        .count();
    (count > 0).then_some(at + count)
}

/// The value after the newest `/KEY` (not followed by `[A-Za-z0-9#]`) that `accept` takes.
pub(super) fn last_value(
    text: &[u8],
    key: &str,
    accept: Option<&dyn Fn(&Value) -> bool>,
) -> Option<Value> {
    let needle = format!("/{key}");
    let needle = needle.as_bytes();
    (0..text.len().saturating_sub(needle.len() - 1))
        .rev()
        .filter(|&at| &text[at..at + needle.len()] == needle)
        .filter(|&at| {
            let next = text.get(at + needle.len());
            !next.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'#')
        })
        .find_map(|at| {
            let value = parse(text, at + needle.len()).map(|(value, _)| value);
            let accepted = accept.is_none_or(|accept| value.as_ref().is_some_and(accept));
            accepted.then_some(value)
        })
        .flatten()
}

/// Reads the PDF object at `start`.
pub(super) fn parse(text: &[u8], start: usize) -> Parsed {
    let index = skip(text, start);
    let char = *text.get(index)?;
    if text[index..].starts_with(b"<<") {
        return dictionary(text, index);
    }
    match char {
        b'<' => hex_string(text, index),
        b'(' => literal(text, index),
        b'[' => array(text, index),
        _ => token(text, index),
    }
}

fn dictionary(text: &[u8], index: usize) -> Parsed {
    let mut map = Dict::new();
    let mut at = skip(text, index + 2);
    while at < text.len() && !text[at..].starts_with(b">>") {
        let (key, end) = parse(text, at)?;
        let Value::Name(key) = key else {
            return None;
        };
        let (value, end) = parse(text, end)?;
        map.insert(key[1..].to_string(), value);
        at = skip(text, end);
    }
    Some((Value::Dict(map), at + 2))
}

fn array(text: &[u8], index: usize) -> Parsed {
    let mut items = Vec::new();
    let mut at = skip(text, index + 1);
    while at < text.len() && text[at] != b']' {
        let (item, end) = parse(text, at)?;
        items.push(item);
        at = skip(text, end);
    }
    Some((Value::Array(items), at + 1))
}

fn hex_string(text: &[u8], index: usize) -> Parsed {
    let end = index + text[index..].iter().position(|b| *b == b'>')?;
    let mut digits: Vec<u8> = text[index + 1..end]
        .iter()
        .copied()
        .filter(u8::is_ascii_hexdigit)
        .collect();
    if digits.len() % 2 == 1 {
        digits.push(b'0');
    }
    let bytes = digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap_or("00"), 16).unwrap_or(0))
        .collect();
    Some((Value::Bytes(bytes), end + 1))
}

fn token(text: &[u8], index: usize) -> Parsed {
    let window = &text[index..(index + 256).min(text.len())];
    let slash = usize::from(window.first() == Some(&b'/'));
    let length = slash
        + window[slash..]
            .iter()
            .take_while(|b| !delimiter(**b))
            .count();
    let token = latin1(&window[..length]);
    let end = index + length;
    if token.starts_with('/') {
        return Some((Value::Name(token), end));
    }
    if token == "true" || token == "false" {
        return Some((Value::Bool(token == "true"), end));
    }
    if !is_number(&token) {
        return (!token.is_empty()).then_some((Value::Unknown, end));
    }
    if token.bytes().all(|b| b.is_ascii_digit())
        && let Some((generation, consumed)) = reference(&text[end..(end + 32).min(text.len())])
    {
        let id = token.parse().unwrap_or(0);
        return Some((Value::Ref { id, generation }, end + consumed));
    }
    Some((Value::Number(token.parse().unwrap_or(0.0)), end))
}

/// `^[+-]?(\d+\.?\d*|\.\d+)$`
fn is_number(token: &str) -> bool {
    let body = token.strip_prefix(['+', '-']).unwrap_or(token);
    let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let dotted = body.contains('.');
    digits(whole) && digits(fraction) && (!whole.is_empty() || (dotted && !fraction.is_empty()))
}

/// `^\s+(\d+)\s+R(?![^delimiters])` within the 32 bytes after a number: the generation and the bytes consumed.
fn reference(window: &[u8]) -> Option<(u64, usize)> {
    let start = spaces(window, 0)?;
    let digits = window[start..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let after = spaces(window, start + digits)?;
    if window.get(after) != Some(&b'R') {
        return None;
    }
    if window.get(after + 1).is_some_and(|b| !delimiter(*b)) {
        return None;
    }
    let generation = latin1(&window[start..start + digits]).parse().ok()?;
    Some((generation, after + 1))
}

fn literal(text: &[u8], start: usize) -> Parsed {
    let mut bytes = Vec::new();
    let mut depth = 1;
    let mut at = start + 1;
    while at < text.len() {
        let char = text[at];
        if char == b')' {
            depth -= 1;
            if depth == 0 {
                return Some((Value::Bytes(bytes), at + 1));
            }
        }
        if char == b'(' {
            depth += 1;
        }
        if char != b'\\' {
            bytes.push(char);
            at += 1;
            continue;
        }
        at += 1;
        at = escape(text, at, &mut bytes)? + 1;
    }
    None
}

/// Reads the escape whose first character is at `at`; returns the index of its last character.
fn escape(text: &[u8], at: usize, bytes: &mut Vec<u8>) -> Option<usize> {
    let next = *text.get(at)?;
    let octal = text[at..(at + 3).min(text.len())]
        .iter()
        .take_while(|b| (b'0'..=b'7').contains(*b))
        .count();
    if octal > 0 {
        let value = u32::from_str_radix(&latin1(&text[at..at + octal]), 8).unwrap_or(0);
        bytes.push((value & 255) as u8);
        return Some(at + octal - 1);
    }
    if next == b'\r' && text.get(at + 1) == Some(&b'\n') {
        return Some(at + 1);
    }
    if next == b'\r' || next == b'\n' {
        return Some(at);
    }
    bytes.push(match next {
        b'n' => 10,
        b'r' => 13,
        b't' => 9,
        b'b' => 8,
        b'f' => 12,
        other => other,
    });
    Some(at)
}

fn skip(text: &[u8], start: usize) -> usize {
    let mut at = start;
    while at < text.len() {
        if pdf_space(text[at]) {
            at += 1;
            continue;
        }
        if text[at] != b'%' {
            return at;
        }
        while at < text.len() && text[at] != b'\n' && text[at] != b'\r' {
            at += 1;
        }
    }
    at
}
