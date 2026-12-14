//! Bun's and Node's argument checks for the path functions, and the JavaScript views of host values they need
//! (class names, truthiness, `String(value)`).

use super::{Units, units};
use crate::host::HostValue;

// Bun's `validateString` for the path functions: `The "<name>" property must be of type string, got <type>`.
pub(super) fn type_error(message: String) -> HostValue {
    HostValue::error("TypeError", message)
}

pub(super) fn type_name(value: &HostValue) -> &'static str {
    match value {
        HostValue::Undefined => "undefined",
        HostValue::Null => "object",
        HostValue::Bool(_) => "boolean",
        HostValue::Number(_) => "number",
        HostValue::String(_) => "string",
        HostValue::Array(_) | HostValue::SparseArray { .. } => "array",
        HostValue::Function(_) => "function",
        HostValue::Unrepresentable(what) if what == "a symbol" => "symbol",
        HostValue::Unrepresentable(what) if what == "a bigint" => "bigint",
        _ => "object",
    }
}

pub(super) fn string_arg(value: &HostValue, name: &str) -> Result<Units, HostValue> {
    match value {
        HostValue::String(s) => Ok(units(s)),
        other => Err(type_error(format!(
            "The \"{name}\" property must be of type string, got {}",
            type_name(other)
        ))),
    }
}

// Node's own `validateString` (Bun's `matchesGlob` checks its arguments in JavaScript):
// `The "<name>" argument must be of type string. Received <what>`.
pub(super) fn node_string_arg(value: &HostValue, name: &str) -> Result<String, HostValue> {
    let received = match value {
        HostValue::String(s) => return Ok(s.clone()),
        HostValue::Undefined => "undefined".to_string(),
        HostValue::Null => "null".to_string(),
        HostValue::Bool(b) => format!("type boolean ({b})"),
        HostValue::Number(n) => format!(
            "type number ({})",
            if *n == 0.0 {
                "0".into()
            } else {
                crate::number::to_string(*n)
            }
        ),
        HostValue::Function(f) => format!("function {}", f.name()),
        HostValue::Unrepresentable(what) if what == "a symbol" => {
            "type symbol (Symbol())".to_string()
        }
        HostValue::Unrepresentable(what) if what == "a bigint" => "type bigint".to_string(),
        other => format!("an instance of {}", class_name(other)),
    };
    Err(type_error(format!(
        "The \"{name}\" argument must be of type string. Received {received}"
    )))
}

// The class of an object the host received: what a program value crossed as.
fn class_name(value: &HostValue) -> String {
    match value {
        HostValue::Array(_) | HostValue::SparseArray { .. } => "Array".into(),
        HostValue::Date(_) => "Date".into(),
        HostValue::RegExp { .. } => "RegExp".into(),
        HostValue::Url(_) => "URL".into(),
        HostValue::SearchParams(_) => "URLSearchParams".into(),
        HostValue::Headers(_) => "Headers".into(),
        HostValue::Map(_) => "Map".into(),
        HostValue::Set(_) => "Set".into(),
        HostValue::Bytes(_) => "Uint8Array".into(),
        HostValue::Buffer(_) => "Buffer".into(),
        HostValue::Error { name, .. } => match crate::interp::errors::ErrorType::from_name(name) {
            Some(_) => name.clone(),
            None => "Error".into(),
        },
        _ => "Object".into(),
    }
}

// JavaScript truthiness of a host value.
pub(super) fn truthy(value: &HostValue) -> bool {
    match value {
        HostValue::Undefined | HostValue::Null => false,
        HostValue::Bool(b) => *b,
        HostValue::Number(n) => *n != 0.0 && !n.is_nan(),
        HostValue::String(s) => !s.is_empty(),
        _ => true,
    }
}

// `String(value)` of a host value, as a template literal gives it.
pub(super) fn to_js_string(value: &HostValue) -> String {
    match value {
        HostValue::Undefined => "undefined".into(),
        HostValue::Null => "null".into(),
        HostValue::Bool(b) => b.to_string(),
        HostValue::Number(n) => crate::number::to_string(*n),
        HostValue::String(s) => s.clone(),
        HostValue::Array(items) => items
            .iter()
            .map(|item| match item {
                HostValue::Undefined | HostValue::Null => String::new(),
                other => to_js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        HostValue::Date(t) => crate::stdlib::date::to_display(*t),
        HostValue::RegExp { source, flags } => format!("/{source}/{flags}"),
        HostValue::Url(href) => href.clone(),
        HostValue::SearchParams(pairs) => url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish(),
        HostValue::Bytes(bytes) => bytes
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(","),
        HostValue::Buffer(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        HostValue::Error { name, message, .. } => match (name.is_empty(), message.is_empty()) {
            (_, true) => name.clone(),
            (true, false) => message.clone(),
            _ => format!("{name}: {message}"),
        },
        HostValue::Function(f) => format!("function {}() {{\n    [native code]\n}}", f.name()),
        HostValue::Map(_) => "[object Map]".into(),
        HostValue::Set(_) => "[object Set]".into(),
        HostValue::Headers(_) => "[object Headers]".into(),
        _ => "[object Object]".into(),
    }
}
