//! Effect Schema decoders for a single binding: `BindingValue`, `BindingItem`, `KeyStroke`
//! and `BindingObject`.

use serde_json::{Map, Value};

/// Decode `BindingValue = false | "none" | BindingItem | BindingItem[]`.
pub fn decode_binding_value(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(false) => Some(Value::Bool(false)),
        Value::Array(items) => items
            .iter()
            .map(decode_binding_item)
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        other => decode_binding_item(other),
    }
}

/// Decode `BindingItem = string | KeyStroke | BindingObject` (first matching member wins).
pub fn decode_binding_item(value: &Value) -> Option<Value> {
    match value {
        Value::String(s) => Some(Value::String(s.clone())),
        Value::Object(_) => decode_key_stroke(value).or_else(|| decode_binding_object(value)),
        _ => None,
    }
}

const KEY_STROKE_FLAGS: [&str; 5] = ["ctrl", "shift", "meta", "super", "hyper"];

/// `KeyStroke = { name: string, ctrl?, shift?, meta?, super?, hyper?: boolean }`.
pub fn decode_key_stroke(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();
    out.insert(
        "name".into(),
        Value::String(object.get("name")?.as_str()?.to_string()),
    );
    for flag in KEY_STROKE_FLAGS {
        if let Some(v) = object.get(flag) {
            out.insert(flag.into(), Value::Bool(v.as_bool()?));
        }
    }
    Some(Value::Object(out))
}

const BINDING_OBJECT_KEYS: [&str; 4] = ["key", "event", "preventDefault", "fallthrough"];

/// `BindingObject = { key: string | KeyStroke, event?: "press"|"release", preventDefault?, fallthrough?: boolean, [k]: unknown }`.
pub fn decode_binding_object(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();
    let key = object.get("key")?;
    let key = match key {
        Value::String(s) => Value::String(s.clone()),
        other => decode_key_stroke(other)?,
    };
    out.insert("key".into(), key);
    if let Some(event) = object.get("event") {
        match event.as_str() {
            Some("press") | Some("release") => {
                out.insert("event".into(), event.clone());
            }
            _ => return None,
        }
    }
    for flag in ["preventDefault", "fallthrough"] {
        if let Some(v) = object.get(flag) {
            out.insert(flag.into(), Value::Bool(v.as_bool()?));
        }
    }
    for (k, v) in object {
        if !BINDING_OBJECT_KEYS.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    Some(Value::Object(out))
}
