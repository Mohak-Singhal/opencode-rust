//! Wire shapes for asks: `session/request_permission` params and the conversion between server
//! forms and ACP elicitation schemas and answers.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::diffs::permission_previews;
use super::protocol::{Caps, absolutize, s};
use super::tools::{canonical, locations, pending_tool_call};
use super::turn::{Child, Tracked, child_meta};

pub(super) fn permission_params(
    root: &str,
    cwd: &str,
    data: &Value,
    tool: Option<&Tracked>,
    child: Option<&Child>,
) -> Value {
    let tool_name = tool
        .map(|t| t.name.clone())
        .unwrap_or_else(|| s(data, "action").to_string());
    let input = tool
        .map(|t| t.input.clone())
        .or_else(|| data.get("metadata").filter(|m| m.is_object()).cloned())
        .unwrap_or(json!({}));
    let str_of = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
    let previews = permission_previews(&tool_name, &input, data.get("metadata"), cwd);
    let title = match canonical(&tool_name).as_str() {
        _ if previews.len() > 1 => Some(format!("{} files", previews.len())),
        "external_directory" => str_of("description")
            .or_else(|| str_of("command"))
            .or_else(|| str_of("parentDir")),
        "webfetch" => str_of("url"),
        "websearch" => str_of("query"),
        "grep" | "glob" => str_of("pattern"),
        "read" | "edit" | "write" | "patch" => str_of("path")
            .or_else(|| str_of("filePath"))
            .or_else(|| previews.first().map(|p| s(p, "path").to_string())),
        _ => None,
    };
    let prefixed = |id: &str| match child {
        Some(c) => format!("{}:{id}", c.id),
        None => id.to_string(),
    };
    let title = title.map(|t| {
        match child
            .and_then(|c| c.title.as_ref())
            .filter(|t| !t.is_empty())
        {
            Some(ct) => format!("{ct}: {t}"),
            None => t,
        }
    });
    let call_id = prefixed(tool.map(|t| t.id.as_str()).unwrap_or(s(data, "id")));
    let mut call = pending_tool_call(
        &call_id,
        &tool_name,
        &input,
        title.as_deref().or(child.and_then(|c| c.title.as_deref())),
        cwd,
    );
    let mut locs = locations(&tool_name, &input, cwd);
    if locs.as_array().is_some_and(|a| a.is_empty())
        && ["read", "edit", "external_directory"].contains(&s(data, "action"))
    {
        let mut seen: Vec<String> = vec![];
        for r in data
            .get("resources")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let r = r.as_str().unwrap_or("").trim_end_matches("/*").to_string();
            if r.is_empty() || r.contains('*') || r.contains('?') {
                continue;
            }
            let a = absolutize(&r, cwd);
            if !seen.contains(&a) {
                seen.push(a);
            }
        }
        locs = Value::Array(seen.into_iter().map(|p| json!({"path": p})).collect());
    }
    let o = call
        .as_object_mut()
        .expect("call is built as a JSON object");
    match tool {
        Some(t) => {
            o.insert("name".into(), json!(t.name));
        }
        None => {
            o.remove("name");
            o.remove("rawInput");
        }
    }
    o.insert("locations".into(), locs);
    if !previews.is_empty() {
        o.insert("content".into(), Value::Array(previews));
    }
    if let Some(c) = child {
        o.insert("_meta".into(), child_meta(c));
    }
    json!({
        "sessionId": root,
        "toolCall": call,
        "options": [
            {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
            {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
            {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
        ],
    })
}

/// `requestedSchema(form, caps)`
pub(super) fn form_schema(form: &Value, caps: Caps) -> Option<Value> {
    if !caps.form_elicitation {
        return None;
    }
    let kind = form.pointer("/metadata/kind").and_then(Value::as_str)?;
    if kind != "question" && kind != "websearch.provider" {
        return None;
    }
    let fields = form
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if has_unsupported_field(&fields) {
        return None;
    }
    let visible: Vec<&Value> = fields
        .iter()
        .filter(|f| f.get("hidden") != Some(&json!(true)))
        .collect();
    if has_unsupported_select(&fields, &visible) {
        return None;
    }
    let mut properties = Map::new();
    for f in &visible {
        insert_field_property(f, &mut properties);
    }
    Some(
        json!({"type": "object", "properties": properties, "required": visible.iter().filter(|f| f.get("required") == Some(&json!(true))).map(|f| f.get("key")).collect::<Vec<_>>()}),
    )
}

fn has_options(f: &Value) -> bool {
    s(f, "type") == "multiselect" || f.get("options").is_some()
}

fn clean(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.into_iter().filter(|(_, v)| !v.is_null()).collect()),
        v => v,
    }
}

/// Adds the schema property (and any `_custom` companion) for one visible form field.
fn insert_field_property(f: &Value, properties: &mut Map<String, Value>) {
    let key = s(f, "key").to_string();
    let required = f.get("required") == Some(&json!(true));
    let base = |extra: Value| {
        let mut o = json!({"title": f.get("title"), "description": f.get("description")});
        if let Value::Object(e) = extra {
            o.as_object_mut()
                .expect("o is a json! object literal")
                .extend(e);
        }
        o
    };
    let string_constraints = || {
        let min = f.get("minLength").and_then(Value::as_i64);
        json!({"format": f.get("format"), "minLength": if required { Some(min.unwrap_or(0).max(1)) } else { min }, "maxLength": f.get("maxLength"), "pattern": f.get("pattern")})
    };
    let options = || -> Value {
        Value::Array(f.get("options").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|o| clean(json!({"const": o.get("value"), "title": o.get("label"), "description": o.get("description")}))).collect())
    };
    let other = |desc: &str| {
        let mut o = json!({"type": "string", "title": format!("{} (other)", f.get("title").and_then(Value::as_str).unwrap_or(&key)), "description": desc});
        if s(f, "type") == "string"
            && let Value::Object(c) = string_constraints()
        {
            o.as_object_mut()
                .expect("o is a json! object literal")
                .extend(c);
        }
        clean(o)
    };
    match s(f, "type") {
        "string" if !has_options(f) => {
            let mut p = base(json!({"type": "string"}));
            if let Value::Object(c) = string_constraints() {
                p.as_object_mut()
                    .expect("base() returns an object")
                    .extend(c);
            }
            p["default"] = f.get("default").cloned().unwrap_or(Value::Null);
            properties.insert(key.clone(), clean(reorder_type(p)));
        }
        "string" => {
            let p =
                base(json!({"type": "string", "oneOf": options(), "default": f.get("default")}));
            properties.insert(key.clone(), clean(reorder_type(p)));
            if f.get("custom") == Some(&json!(true)) {
                properties.insert(format!("{key}_custom"), other("Type your own answer"));
            }
        }
        "multiselect" => {
            let min = f.get("minItems").and_then(Value::as_i64);
            let p = base(
                json!({"type": "array", "items": {"anyOf": options()}, "minItems": if required { Some(min.unwrap_or(0).max(1)) } else { min }, "maxItems": f.get("maxItems"), "default": f.get("default")}),
            );
            properties.insert(key.clone(), clean(reorder_type(p)));
            if f.get("custom") == Some(&json!(true)) {
                properties.insert(format!("{key}_custom"), other("Add your own answer"));
            }
        }
        "number" | "integer" => {
            let p = base(
                json!({"type": s(f, "type"), "minimum": f.get("minimum"), "maximum": f.get("maximum"), "default": f.get("default")}),
            );
            properties.insert(key.clone(), clean(reorder_type(p)));
        }
        _ => {
            let p = base(json!({"type": "boolean", "default": f.get("default")}));
            properties.insert(key.clone(), clean(reorder_type(p)));
        }
    }
}

/// True when any field is credential-like, external, conditional, or hidden-required without a default.
fn has_unsupported_field(fields: &[Value]) -> bool {
    let credential = regex::Regex::new(
        r"(?i)password|passphrase|secret|token|api[_ -]?key|credential|private[_ -]?key",
    )
    .expect("constant regex");
    for f in fields {
        let mut texts = vec![
            s(f, "key").to_string(),
            s(f, "title").to_string(),
            s(f, "description").to_string(),
        ];
        if matches!(s(f, "type"), "string" | "multiselect") {
            texts.extend(
                f.get("options")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|o| s(o, "label").to_string()),
            );
        }
        if texts
            .iter()
            .any(|t| !t.is_empty() && credential.is_match(t))
        {
            return true;
        }
        if s(f, "type") == "external"
            || f.get("when")
                .and_then(Value::as_array)
                .is_some_and(|w| !w.is_empty())
        {
            return true;
        }
        if f.get("hidden") == Some(&json!(true))
            && f.get("required") == Some(&json!(true))
            && f.get("default").is_none()
        {
            return true;
        }
    }
    false
}

/// True when a select field's defaults or custom answer cannot be expressed in a form schema.
fn has_unsupported_select(fields: &[Value], visible: &[&Value]) -> bool {
    let keys: HashSet<String> = fields.iter().map(|f| s(f, "key").to_string()).collect();
    for f in visible {
        if !matches!(s(f, "type"), "string" | "multiselect") || !has_options(f) {
            continue;
        }
        let values: HashSet<String> = f
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|o| s(o, "value").to_string())
            .collect();
        let defaults: Vec<String> = match f.get("default") {
            Some(Value::String(d)) => vec![d.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        if defaults.iter().any(|d| !values.contains(d)) {
            return true;
        }
        if f.get("custom") == Some(&json!(true)) {
            if f.get("required") == Some(&json!(true))
                || keys.contains(&format!("{}_custom", s(f, "key")))
            {
                return true;
            }
            if s(f, "type") == "multiselect"
                && (f.get("minItems").is_some() || f.get("maxItems").is_some())
            {
                return true;
            }
        }
    }
    false
}

fn reorder_type(v: Value) -> Value {
    let Value::Object(mut o) = v else { return v };
    let mut out = Map::new();
    if let Some(t) = o.remove("type") {
        out.insert("type".into(), t);
    }
    out.extend(o);
    Value::Object(out)
}

/// `answer(form, response.content)`
pub(super) fn form_answer(form: &Value, content: &Value) -> Option<Value> {
    let content = content.as_object()?;
    let mut out = Map::new();
    for f in form
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let key = s(&f, "key").to_string();
        let value = if s(&f, "type") != "external" && f.get("hidden") == Some(&json!(true)) {
            f.get("default").cloned()
        } else {
            let value = content.get(&key).cloned();
            let selectable = matches!(s(&f, "type"), "string" | "multiselect")
                && f.get("custom") == Some(&json!(true))
                && (s(&f, "type") == "multiselect" || f.get("options").is_some());
            match content
                .get(&format!("{key}_custom"))
                .and_then(Value::as_str)
                .filter(|c| selectable && !c.trim().is_empty())
            {
                None => value,
                Some(custom) if s(&f, "type") == "string" => Some(json!(custom)),
                Some(custom) => match value {
                    Some(Value::Array(mut a)) => {
                        a.push(json!(custom));
                        Some(Value::Array(a))
                    }
                    _ => Some(json!([custom])),
                },
            }
        };
        if let Some(v) = value.filter(|v| !v.is_null()) {
            out.insert(key, v);
        }
    }
    Some(Value::Object(out))
}
