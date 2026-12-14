//! JSDoc rendering: annotation tags, wrapped description lines and type lists.

use super::{is_truthy, obj, render_literal, type_str};
use serde_json::{Map, Value as Json};

fn js_number(v: &Json) -> Option<String> {
    v.as_f64().map(crate::number::to_string)
}

fn doc_tags(schema: &Map<String, Json>) -> Vec<String> {
    let mut tags = Vec::new();
    if schema.get("deprecated") == Some(&Json::Bool(true)) {
        tags.push("@deprecated".to_string());
    }
    if let Some(d) = schema.get("default") {
        tags.push(format!("@default {}", render_literal(d)));
    }
    if let Some(Json::String(f)) = schema.get("format") {
        tags.push(format!("@format {f}"));
    }
    if type_str(schema) == Some("integer") {
        tags.push("@integer".into());
    }
    // Effect 4.0.6 bounds every integer by the safe-integer range; those bounds say nothing.
    let integer = type_str(schema) == Some("integer");
    for key in [
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "minLength",
        "maxLength",
    ] {
        let bound = schema.get(key).and_then(|v| v.as_f64());
        if integer
            && ((key == "minimum" && bound == Some(-9007199254740991.0))
                || (key == "maximum" && bound == Some(9007199254740991.0)))
        {
            continue;
        }
        if let Some(n) = schema.get(key).and_then(js_number) {
            tags.push(format!("@{key} {n}"));
        }
    }
    if let Some(Json::String(p)) = schema.get("pattern") {
        tags.push(format!("@pattern {p}"));
    }
    for key in ["minItems", "maxItems"] {
        if let Some(n) = schema.get(key).and_then(js_number) {
            tags.push(format!("@{key} {n}"));
        }
    }
    if schema.get("uniqueItems") == Some(&Json::Bool(true)) {
        tags.push("@uniqueItems true".into());
    }
    tags
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn is_js_space(c: char) -> bool {
    (c as u32) < 0x10000 && crate::number::is_js_whitespace(c as u16)
}

fn doc_lines(schema: &Map<String, Json>, width: usize) -> Vec<String> {
    let summary = doc_tags(schema).join(" ");
    let description = schema
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or("");
    let mut lines: Vec<String> = description
        .split('\n')
        .map(|l| l.trim_end_matches(is_js_space).to_string())
        .collect();
    while !lines.is_empty() && lines[0].trim_matches(is_js_space).is_empty() {
        lines.remove(0);
    }
    while !lines.is_empty() && lines[lines.len() - 1].trim_matches(is_js_space).is_empty() {
        lines.pop();
    }
    if lines.len() == 1 {
        let inline = format!(
            "{}{} {}",
            lines[0],
            if lines[0].ends_with('.') { "" } else { "." },
            summary
        );
        if !summary.is_empty() && !summary.contains('\n') && width + utf16_len(&inline) + 7 <= 120 {
            return vec![inline];
        }
    }
    let mut out = lines;
    if !summary.is_empty() {
        out.extend(summary.split('\n').map(|s| s.to_string()));
    }
    out
}

fn types_of(schema: &Map<String, Json>) -> Vec<String> {
    match schema.get("type") {
        Some(Json::String(s)) => vec![s.clone()],
        Some(Json::Array(a)) => a
            .iter()
            .filter_map(|t| t.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

// Neutralize `*/` so model-provided schema text cannot terminate generated documentation.
pub(super) fn jsdoc(schema: &Json, pad: &str) -> String {
    let s = obj(schema);
    let mut content = doc_lines(s, pad.len());
    let types = types_of(s);
    let mut append = |label: &str, child: &Json| {
        for (index, line) in doc_lines(obj(child), pad.len() + label.len() + 2)
            .into_iter()
            .enumerate()
        {
            if index == 0 {
                content.push(format!("{label}: {line}"));
            } else {
                content.push(if line.is_empty() {
                    String::new()
                } else {
                    format!("  {line}")
                });
            }
        }
    };
    if types.iter().any(|t| t == "array")
        && let Some(items) = s.get("items")
        && is_truthy(Some(items))
    {
        append("Each item", items);
    }
    if (types.iter().any(|t| t == "object") || is_truthy(s.get("properties")))
        && let Some(ap @ Json::Object(_)) = s.get("additionalProperties")
    {
        let has_props = matches!(s.get("properties"), Some(Json::Object(p)) if !p.is_empty());
        append(
            if has_props {
                "Each additional value"
            } else {
                "Each value"
            },
            ap,
        );
    }
    if content.is_empty() {
        return String::new();
    }
    let escaped: Vec<String> = content.iter().map(|l| l.replace("*/", "* /")).collect();
    if escaped.len() == 1 && pad.len() + utf16_len(&escaped[0]) + 7 <= 120 {
        return format!("{pad}/** {} */\n", escaped[0]);
    }
    let body: Vec<String> = escaped
        .iter()
        .map(|l| {
            if l.is_empty() {
                format!("{pad} *")
            } else {
                format!("{pad} * {l}")
            }
        })
        .collect();
    format!("{pad}/**\n{}\n{pad} */\n", body.join("\n"))
}
