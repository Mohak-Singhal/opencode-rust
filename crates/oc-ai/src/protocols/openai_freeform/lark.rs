//! Lark grammar generation for freeform custom tools.

use super::{Custom, OptionField, PREFIX};
use crate::json::{Object, encode};
use crate::types::Freeform;
use serde_json::{Value, json};

pub(super) fn minimum(schema: &Value) -> f64 {
    schema
        .get("minimum")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NEG_INFINITY)
        .max(
            schema
                .get("exclusiveMinimum")
                .and_then(Value::as_f64)
                .map(|n| n + 1.0)
                .unwrap_or(f64::NEG_INFINITY),
        )
}

pub(super) fn value_rule(schema: &Value) -> Option<String> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if values.is_empty() {
            return None;
        }
        return Some(format!(
            "({})",
            values
                .iter()
                .map(|v| lark_string(&encode(v)))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    match schema.get("type").and_then(Value::as_str)? {
        "boolean" => Some(r#"("true" | "false")"#.into()),
        "number" => Some(r#"/-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/"#.into()),
        "string" => Some(r#"/"(?:[^"\\\x00-\x1f]|\\["\\\/bfnrt]|\\u[0-9a-fA-F]{4})*"/"#.into()),
        "integer" if minimum(schema) >= 1.0 => Some(r#"/[1-9][0-9]*/"#.into()),
        "integer" if minimum(schema) >= 0.0 => Some(r#"/0|[1-9][0-9]*/"#.into()),
        "integer" => Some(r#"/-?(?:0|[1-9][0-9]*)/"#.into()),
        _ => None,
    }
}

fn lark_string(text: &str) -> String {
    encode(&json!(text))
}

pub(super) fn describe(field: &str, fields: &[OptionField]) -> String {
    let required: Vec<&OptionField> = fields.iter().filter(|entry| entry.required).collect();
    let example: Vec<&OptionField> = if required.is_empty() {
        fields
            .iter()
            .find(|item| item.schema.get("type").and_then(Value::as_str) == Some("boolean"))
            .or_else(|| fields.first())
            .into_iter()
            .collect()
    } else {
        required
    };
    let mut out = vec![if fields.iter().any(|item| item.required) {
        format!(
            "Start with a \u{60}{PREFIX}\u{60} line holding a JSON object of the parameters below, then write \u{60}{field}\u{60} from the next line."
        )
    } else {
        format!(
            "To set the parameters below, start with a \u{60}{PREFIX}\u{60} line holding a JSON object of them, then write \u{60}{field}\u{60} from the next line. Leave the line out to use the defaults."
        )
    }];
    for item in fields {
        let kind = item
            .schema
            .get("enum")
            .and_then(Value::as_array)
            .map(|en| {
                format!(
                    "one of {}",
                    en.iter().map(encode).collect::<Vec<_>>().join(", ")
                )
            })
            .unwrap_or_else(|| {
                item.schema
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined")
                    .to_string()
            });
        let info = item
            .schema
            .get("description")
            .and_then(Value::as_str)
            .map(|desc| format!(": {desc}"))
            .unwrap_or_default();
        out.push(format!(
            "- \u{60}{}\u{60} ({}{}){}",
            item.name,
            kind,
            if item.required { ", required" } else { "" },
            info
        ));
    }
    out.push("For example:".into());
    let sample = |schema: &Value| -> Value {
        if let Some(v) = schema
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            return v.clone();
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("boolean") => json!(true),
            Some("string") => json!("..."),
            _ => {
                let number = minimum(schema).max(1.0);
                if number.fract() == 0.0 {
                    json!(number as i64)
                } else {
                    json!(number)
                }
            }
        }
    };
    out.push(format!(
        "{PREFIX} {{{}}}",
        example
            .iter()
            .map(|item| format!(
                "{}: {}",
                encode(&json!(item.name)),
                encode(&sample(&item.schema))
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push(format!("<{field}>"));
    out.join("\n")
}

fn not_starting_with(prefix: &str) -> String {
    let chars: Vec<char> = prefix.chars().collect();
    let escape_regex = |c: char| {
        if r"\^$.*+?()[]{}|/".contains(c) {
            format!("\\{c}")
        } else {
            c.to_string()
        }
    };
    let escape_class = |c: char| {
        if r"\]^-".contains(c) {
            format!("\\{c}")
        } else {
            c.to_string()
        }
    };
    let head = |end: usize| {
        chars[..end]
            .iter()
            .map(|c| escape_regex(*c))
            .collect::<String>()
    };
    let differing = chars
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}[^{}]", head(i), escape_class(*c)))
        .collect::<Vec<_>>()
        .join("|");
    let mut parts = vec![format!("(?:{differing})[\\s\\S]*")];
    parts.extend((1..chars.len()).map(head));
    parts.join("|")
}

pub(super) fn escape_lark_regex_slashes(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'/') {
            out.push('\\');
            out.push('/');
            chars.next();
        } else if ch == '/' {
            out.push('\\');
            out.push('/');
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn line_grammar(fields: &[OptionField], rules: &[String], format: &Freeform) -> String {
    let body = if matches!(format, Freeform::Text { .. }) {
        "ff_body"
    } else {
        "fb_start"
    };
    let plain = if matches!(format, Freeform::Text { .. }) {
        "ff_plain"
    } else {
        body
    };
    let optional = !fields.iter().any(|item| item.required);
    let mut lines = vec![
        format!(
            "start: ff_line {body}{}",
            if optional {
                format!(" | {plain}")
            } else {
                String::new()
            }
        ),
        format!(
            "ff_line: {} \" \"* \"{{\" \" \"* ff_pair (\" \"* \",\" \" \"* ff_pair)* \" \"* \"}}\" \"\\n\"",
            lark_string(PREFIX)
        ),
        format!(
            "ff_pair: {}",
            fields
                .iter()
                .enumerate()
                .map(|(i, item)| format!(
                    "{} \" \"* \":\" \" \"* {}",
                    lark_string(&encode(&json!(item.name))),
                    rules[i]
                ))
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    ];
    match format {
        Freeform::Text { .. } => {
            lines.push(r"ff_body: /[\s\S]+/".into());
            lines.push(format!("ff_plain: /{}/", not_starting_with(PREFIX)));
        }
        Freeform::Regex { pattern, .. } => lines.push(format!(
            "fb_start: /{}/",
            escape_lark_regex_slashes(pattern)
        )),
        Freeform::Lark { grammar, .. } => {
            let renamed = regex::Regex::new(r"(?m)^([ \t]*)start([ \t]*:)")
                .expect("constant regex pattern is valid")
                .replace(grammar, "${1}fb_start${2}")
                .to_string();
            lines.push(renamed);
        }
    }
    lines.join("\n")
}

/// Model-facing grammar for a concrete custom tool.
pub fn grammar_for(custom: &Custom) -> Option<Object> {
    if let Some(options) = &custom.options {
        return options.grammar.as_ref().map(|definition| {
            let mut grammar = Object::new();
            grammar.insert("syntax".into(), json!("lark"));
            grammar.insert("definition".into(), json!(definition));
            grammar
        });
    }
    grammar(&custom.format)
}

/// The format's grammar (`{syntax, definition}`), or `None` for unconstrained text.
pub fn grammar(format: &Freeform) -> Option<Object> {
    let (syntax, definition) = match format {
        Freeform::Text { .. } => return None,
        Freeform::Regex { pattern, .. } => ("regex", pattern),
        Freeform::Lark { grammar, .. } => ("lark", grammar),
    };
    let mut o = Object::new();
    o.insert("syntax".into(), json!(syntax));
    o.insert("definition".into(), json!(definition));
    Some(o)
}
