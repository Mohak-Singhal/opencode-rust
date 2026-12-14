//! Free text helpers for the converter: link destinations and titles, escaping, code languages, and
//! the whitespace and newline normalization of the final output.

use std::rc::Rc;

use super::{Code, Link, Shared};
use crate::html::js;

pub(super) fn same_link(left: &Option<Rc<Link>>, right: &Option<Rc<Link>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

pub(super) fn same_code(left: &Option<Shared<Code>>, right: &Option<Shared<Code>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

pub(super) fn is_inline_code(code: &Option<Shared<Code>>) -> bool {
    code.as_ref().is_some_and(|code| code.borrow().inline)
}

/// `value.replace(/([\\()])/g, "\\$1").replace(/[\t\n\r ]+/g, "%20")`
pub(super) fn destination(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | '(' | ')') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    collapse(&escaped, &['\t', '\n', '\r', ' '], "%20")
}

/// Replace runs of any of `set` with `with`.
fn collapse(value: &str, set: &[char], with: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for c in value.chars() {
        if set.contains(&c) {
            if !in_run {
                out.push_str(with);
                in_run = true;
            }
        } else {
            in_run = false;
            out.push(c);
        }
    }
    out
}

pub(super) fn title(value: Option<&str>) -> String {
    match value {
        Some(value) if !value.is_empty() => {
            let collapsed = collapse(value, &['\t', '\n', '\r', ' '], " ");
            let trimmed = js::trim(&collapsed);
            let mut escaped = String::with_capacity(trimmed.len());
            for c in trimmed.chars() {
                if matches!(c, '\\' | '"') {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            format!(" \"{escaped}\"")
        }
        _ => String::new(),
    }
}

pub(super) fn link_close(link: &Link) -> String {
    format!(
        "]({}{})",
        destination(&link.href),
        title(link.title.as_deref())
    )
}

pub(super) fn inline_marker(name: &str) -> Option<&'static str> {
    match name {
        "strong" | "b" => Some("**"),
        "em" | "i" => Some("*"),
        "s" | "strike" | "del" => Some("~~"),
        _ => None,
    }
}

/// `/(?:language-|lang-)([^\s]+)/` capture group 1.
pub(super) fn code_language(class: &str) -> Option<String> {
    for (index, _) in class.char_indices() {
        let rest = &class[index..];
        let after = if let Some(after) = rest.strip_prefix("language-") {
            after
        } else if let Some(after) = rest.strip_prefix("lang-") {
            after
        } else {
            continue;
        };
        let captured: String = after
            .chars()
            .take_while(|c| !js::is_js_whitespace(*c))
            .collect();
        if !captured.is_empty() {
            return Some(captured);
        }
    }
    None
}

/// Escape one non-whitespace text part.
pub(super) fn escape_text(part: &str) -> String {
    let mut escaped = String::with_capacity(part.len() + 4);
    let bytes = part.as_bytes();
    let mut copied = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        let replacement = match byte {
            b'\\' => "\\\\",
            b'`' => "\\`",
            b'*' => "\\*",
            b'_' => "\\_",
            b'[' => "\\[",
            b']' => "\\]",
            b'<' => "\\<",
            b'>' => "\\>",
            b'|' => "\\|",
            b'~' => "\\~",
            _ => continue,
        };
        escaped.push_str(&part[copied..index]);
        escaped.push_str(replacement);
        copied = index + 1;
    }
    escaped.push_str(&part[copied..]);
    if escaped.starts_with(['#', '+', '-']) {
        escaped.insert(0, '\\');
    }
    let digits = escaped.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && escaped.as_bytes().get(digits) == Some(&b'.') {
        escaped.insert(digits, '\\');
    }
    escaped
}

/// `.replace(/[\t\r\n ]+/g, " ").trim()`
pub(super) fn squash(value: &str) -> String {
    js::trim(&collapse(value, &['\t', '\r', '\n', ' '], " ")).to_string()
}

/// `.replace(/(?<!\\)\|/g, "\\|")`
pub(super) fn escape_pipes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut previous: Option<char> = None;
    for c in value.chars() {
        if c == '|' && previous != Some('\\') {
            out.push('\\');
        }
        out.push(c);
        previous = Some(c);
    }
    out
}

/// `value.replace(/^/gm, prefix)`: JS multiline `^` matches at the start and
/// after every line terminator (`\n`, `\r`, U+2028, U+2029).
pub(super) fn prefix_lines(value: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(value.len() + prefix.len() * 4);
    out.push_str(prefix);
    for c in value.chars() {
        out.push(c);
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            out.push_str(prefix);
        }
    }
    out
}

/// `.replace(/[ \t]+\n/g, (space) => (space.startsWith("  ") ? "  \n" : "\n"))`
fn strip_trailing_space(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b' ' && bytes[index] != b'\t' {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'\n' {
            out.push_str(&value[copied..start]);
            out.push_str(if value[start..].starts_with("  ") {
                "  \n"
            } else {
                "\n"
            });
            index += 1;
            copied = index;
        }
    }
    out.push_str(&value[copied..]);
    out
}

/// `.replace(/\n{3,}/g, "\n\n")`
fn collapse_newlines(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\n' {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index] == b'\n' {
            index += 1;
        }
        if index - start >= 3 {
            out.push_str(&value[copied..start]);
            out.push_str("\n\n");
            copied = index;
        }
    }
    out.push_str(&value[copied..]);
    out
}

/// Length of the `^(?:> )+` match.
fn quote_run(line: &str) -> usize {
    let mut length = 0;
    while line[length..].starts_with("> ") {
        length += 2;
    }
    length
}

pub(super) fn flush_text(pending: &mut String, normalized: &mut Vec<String>) {
    if pending.is_empty() {
        return;
    }
    let cleaned = collapse_newlines(&strip_trailing_space(pending));
    let lines: Vec<&str> = cleaned.split('\n').collect();
    let mut mapped: Vec<String> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if !line.is_empty() {
            mapped.push((*line).to_string());
            continue;
        }
        let before = if index > 0 {
            quote_run(lines[index - 1])
        } else {
            0
        };
        let after = lines
            .get(index + 1)
            .map(|line| quote_run(line))
            .unwrap_or(0);
        if before == 0 || after == 0 || before == after {
            mapped.push(String::new());
            continue;
        }
        mapped.push("> ".repeat(before.min(after) / 2).trim_end().to_string());
    }
    normalized.push(mapped.join("\n"));
    pending.clear();
}
