//! Text helpers for goal prompts: JS-compatible trimming and truncation, escaping, rendering, and descriptions.

use serde_json::Value;

use super::{CONTINUATION, Goal};

/// The Standard Schema failure message of `Struct({sessionID: String})`, as the RPC service reports it.
pub(super) fn invalid_input(input: &Value) -> String {
    match input {
        Value::Object(o) => match o.get("sessionID") {
            None => "Missing key\n  at [\"sessionID\"]".to_string(),
            Some(_) => "Expected string\n  at [\"sessionID\"]".to_string(),
        },
        _ => "Expected object".to_string(),
    }
}

// ---------------------------------------------------------------------------------- text helpers

/// JS `\s`.
pub(super) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim`.
pub(super) fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// `text.replace(/\s+/g, " ")`
pub(super) fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if js_space(c) {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

pub(super) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `truncate(text, length)`: whitespace collapsed, at most `length` UTF-16 units with `…`.
pub fn truncate(text: &str, length: usize) -> String {
    let line = collapse(text);
    if utf16_len(&line) <= length {
        return line;
    }
    let mut out = String::new();
    let mut units = 0;
    for c in line.chars() {
        if units + c.len_utf16() > length - 1 {
            break;
        }
        units += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

/// `escape(text)`
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `render(template, values)`: one pass over `${key}`, unknown keys kept.
pub fn render(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if name_len > 0 && after[name_len..].starts_with('}') {
            let name = &after[..name_len];
            match values.iter().find(|(k, _)| *k == name) {
                Some((_, v)) => out.push_str(v),
                None => out.push_str(&rest[start..start + 2 + name_len + 1]),
            }
            rest = &after[name_len + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `unquote(text)`: `/goal "Ship the release"` and `/goal Ship the release` set the same objective.
pub fn unquote(text: &str) -> String {
    let mut chars = text.chars();
    let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
        return text.to_string();
    };
    let close = match first {
        '"' => '"',
        '\'' => '\'',
        '“' => '”',
        '‘' => '’',
        _ => return text.to_string(),
    };
    if !matches!(last, '"' | '\'' | '”' | '’') || last != close {
        return text.to_string();
    }
    js_trim(&text[first.len_utf8()..text.len() - last.len_utf8()]).to_string()
}

pub(super) fn continuation(goal: &Goal, feedback: &[Option<&str>]) -> String {
    let feedback: Vec<&str> = feedback
        .iter()
        .filter_map(|f| f.filter(|s| !s.is_empty()))
        .collect();
    render(
        CONTINUATION,
        &[
            ("objective", &escape(goal.objective())),
            ("feedback", &feedback.join("\n")),
        ],
    )
}

/// Every goal prompt wraps the objective the same way, so this marks the objective as visible to the model.
pub(super) fn objective_block(objective: &str) -> String {
    format!(
        "<untrusted_objective>\n{}\n</untrusted_objective>",
        escape(objective)
    )
}

pub(super) fn same_reason(previous: Option<&str>, next: &str) -> bool {
    let normalize = |t: &str| collapse(&js_trim(t).to_lowercase());
    previous.is_some_and(|p| normalize(p) == normalize(next))
}

pub(super) fn describe(goal: &Goal) -> String {
    let status = match goal.status() {
        "active" => "Goal active",
        "paused" => "Goal paused",
        _ => "Goal achieved",
    };
    let mut parts = vec![format!("{status}: {}", goal.objective())];
    if let Some(reason) = goal.reason().filter(|r| !r.is_empty()) {
        parts.push(reason.to_string());
    }
    parts.join("\n")
}
