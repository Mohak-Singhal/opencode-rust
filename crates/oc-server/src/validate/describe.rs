//! Schema inspection helpers: `$ref` resolution, literals, runtime types and expected-type text.

use serde_json::Value;

use super::{DEFINITIONS, DOC, Issue, Seg, issue};

pub(super) fn deref(schema: &Value) -> (&Value, Option<&str>) {
    let mut current = schema;
    let mut name = None;
    for _ in 0..16 {
        let Some(r) = current.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let n = r.rsplit('/').next().unwrap_or(r);
        name.get_or_insert(n);
        let found = if r.starts_with("#/$defs/") {
            DEFINITIONS.read().get(n).copied()
        } else {
            DOC.components.get(n)
        };
        match found {
            Some(next) => current = next,
            None => break,
        }
    }
    (current, name)
}

pub(super) fn literals(schema: &Value) -> Option<&Vec<Value>> {
    schema.get("enum").and_then(Value::as_array)
}

/// A single-literal schema (`enum: [x]` or `const: x`).
pub(super) fn literal(schema: &Value) -> Option<&Value> {
    if let Some(c) = schema.get("const") {
        return Some(c);
    }
    literals(schema).filter(|l| l.len() == 1).map(|l| &l[0])
}

pub(super) fn same_literal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

pub(super) fn js(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

pub(super) fn type_of(schema: &Value) -> Option<&str> {
    schema.get("type").and_then(Value::as_str)
}

pub(super) fn runtime_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(super) fn is_empty_object(schema: &Value) -> bool {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .is_none_or(|p| p.is_empty())
        && schema
            .get("additionalProperties")
            .is_none_or(|a| a == &Value::Bool(false))
        && schema.get("patternProperties").is_none()
}

/// `SchemaAST.getExpected` (identifier first).
fn expected(schema: &Value, name: Option<&str>) -> String {
    let (schema, inner) = deref(schema);
    if let Some(n) = name.or(inner) {
        return n.to_string();
    }
    if let Some(members) = schema.get("anyOf").and_then(Value::as_array) {
        let mut seen = Vec::new();
        for m in members {
            let e = expected(m, None);
            if !seen.contains(&e) {
                seen.push(e);
            }
        }
        return seen.join(" | ");
    }
    if let Some(l) = literals(schema) {
        return l.iter().map(js).collect::<Vec<_>>().join(" | ");
    }
    if let Some(c) = schema.get("const") {
        return js(c);
    }
    match type_of(schema) {
        Some("string") => "string".into(),
        Some("number") | Some("integer") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        Some("array") => "array".into(),
        Some("object")
            if is_empty_object(schema) && schema.get("additionalProperties").is_none() =>
        {
            "object".into()
        }
        Some("object") => "object".into(),
        _ => "unknown".into(),
    }
}

pub(super) fn mismatch(path: &[Seg], schema: &Value, name: Option<&str>) -> Issue {
    issue(path, format!("Expected {}", expected(schema, name)))
}
