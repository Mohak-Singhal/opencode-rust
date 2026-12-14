//! Diagnostic recording, decode/encode wrappers and legacy/native merge helpers shared by the
//! normalization passes.

use serde::Serialize;
use serde_json::Value;

use crate::decode::{Decode, deep_equal, encode, record};

use super::{Diagnostic, DiagnosticKind, Diags, MSG_CONFLICT, MSG_INVALID, MSG_UNSUPPORTED, Obj};

pub(super) fn p(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

pub(super) fn with(path: &[String], extra: &str) -> Vec<String> {
    let mut out = path.to_vec();
    out.push(extra.to_string());
    out
}

pub(super) fn invalid(path: Vec<String>, d: &mut Diags) {
    d.push(Diagnostic {
        kind: DiagnosticKind::Invalid,
        path,
        message: MSG_INVALID,
    });
}

fn conflict(path: Vec<String>, d: &mut Diags) {
    d.push(Diagnostic {
        kind: DiagnosticKind::Conflict,
        path,
        message: MSG_CONFLICT,
    });
}

pub(super) fn unsupported_if_present(value: &Obj, key: &str, path: Vec<String>, d: &mut Diags) {
    if value.contains_key(key) {
        d.push(Diagnostic {
            kind: DiagnosticKind::Unsupported,
            path,
            message: MSG_UNSUPPORTED,
        });
    }
}

/// `decodeValue`: decode with a custom decoder, emitting `invalid` on failure.
pub(super) fn decode_value<T>(
    f: impl Fn(&Value) -> Option<T>,
    value: &Value,
    path: Vec<String>,
    d: &mut Diags,
) -> Option<T> {
    let out = f(value);
    if out.is_none() {
        invalid(path, d);
    }
    out
}

/// `decodeEncoded`: decode + encode (canonical JSON).
pub(super) fn decode_encoded<T: Decode + Serialize>(
    value: &Value,
    path: Vec<String>,
    d: &mut Diags,
) -> Option<Value> {
    decode_value(T::decode, value, path, d).map(|v| encode(&v))
}

pub(super) fn decode_encoded_with<T: Serialize>(
    f: impl Fn(&Value) -> Option<T>,
    value: &Value,
    path: Vec<String>,
    d: &mut Diags,
) -> Option<Value> {
    decode_value(f, value, path, d).map(|v| encode(&v))
}

/// `canonical`: decode then encode (the value is known to be valid).
pub(super) fn canonical<T: Decode + Serialize>(value: Value) -> Value {
    T::decode(&value).map(|v| encode(&v)).unwrap_or(value)
}

/// `decodeMap`: undefined → `{}`; non-record → invalid; per-entry recovery.
pub(super) fn decode_map<T>(
    value: Option<&Value>,
    path: &[String],
    d: &mut Diags,
    f: impl Fn(&Value, Vec<String>, &mut Diags) -> Option<T>,
) -> Vec<(String, T)> {
    let Some(value) = value else { return vec![] };
    let Some(o) = record(value) else {
        invalid(path.to_vec(), d);
        return vec![];
    };
    o.iter()
        .filter_map(|(name, raw)| f(raw, with(path, name), d).map(|v| (name.clone(), v)))
        .collect()
}

/// `decodeList`: undefined → `[]`; non-array → invalid; per-item recovery (index path).
pub(super) fn decode_list<T>(
    value: Option<&Value>,
    path: &[String],
    d: &mut Diags,
    f: impl Fn(&Value, Vec<String>, &mut Diags) -> Option<T>,
) -> Vec<T> {
    let Some(value) = value else { return vec![] };
    let Some(items) = value.as_array() else {
        invalid(path.to_vec(), d);
        return vec![];
    };
    items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| f(item, with(path, &i.to_string()), d))
        .collect()
}

pub(super) fn to_obj(entries: Vec<(String, Value)>) -> Obj {
    let mut out = Obj::new();
    for (k, v) in entries {
        out.insert(k, v);
    }
    out
}

/// `mergeMaps(legacy, native)`: union, native entry wins per name, conflict per differing name.
pub(super) fn merge_maps(legacy: Obj, native: Obj, path: &[String], d: &mut Diags) -> Obj {
    let mut result = legacy;
    for (name, value) in native {
        if let Some(existing) = result.get(&name)
            && !deep_equal(existing, &value)
        {
            conflict(with(path, &name), d);
        }
        result.insert(name, value);
    }
    result
}

pub(super) fn merge_map(
    target: &mut Obj,
    key: &str,
    legacy: Obj,
    native: Obj,
    present: bool,
    d: &mut Diags,
) {
    let merged = merge_maps(legacy, native, &p(&[key]), d);
    if present {
        target.insert(key.into(), Value::Object(merged));
    }
}

/// `overlay`: later value wins, conflict if differs.
pub(super) fn overlay(target: &mut Obj, key: &str, value: Value, path: Vec<String>, d: &mut Diags) {
    if let Some(existing) = target.get(key)
        && !deep_equal(existing, &value)
    {
        conflict(path, d);
    }
    target.insert(key.into(), value);
}

/// `prefer(legacy, native)`: native wins; conflict only if both defined and not deep-equal.
pub(super) fn prefer(
    legacy: Option<Value>,
    native: Option<Value>,
    path: Vec<String>,
    d: &mut Diags,
) -> Option<Value> {
    let Some(native) = native else { return legacy };
    if let Some(legacy) = &legacy
        && !deep_equal(legacy, &native)
    {
        conflict(path, d);
    }
    Some(native)
}

pub(super) fn is_record(v: Option<&Value>) -> bool {
    v.is_some_and(Value::is_object)
}

pub(super) fn is_array(v: Option<&Value>) -> bool {
    v.is_some_and(Value::is_array)
}
