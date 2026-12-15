//! Response reading/classification for `invoke` (`runtime.ts` response half;
//! extracted from `runtime.rs`).

use serde_json::Value as Json;

use super::super::types::Plan;
use super::{MAX_RESPONSE_BODY_BYTES, tool_error};
use crate::data::js_ordered;
use crate::host::{HttpResponse, ToolCallError};

pub(super) fn header<'r>(response: &'r HttpResponse, name: &str) -> Option<String> {
    let values: Vec<&'r str> = response
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join(", "))
    }
}

/// `Number.parseInt(value, 10)` restricted to what the size check needs.
pub(super) fn parse_int(value: &str) -> f64 {
    let units: Vec<u16> = value.encode_utf16().collect();
    crate::number::parse_int(&units, 10.0)
}

pub(super) fn read_response_body(
    response: &HttpResponse,
    plan: &Plan,
) -> Result<String, ToolCallError> {
    let exceeds = || {
        tool_error(format!(
            "{} {} response exceeds 50 MiB.",
            plan.operation.method, plan.operation.path
        ))
    };
    if let Some(length) = header(response, "content-length") {
        let parsed = parse_int(&length);
        let safe =
            parsed.is_finite() && parsed.fract() == 0.0 && parsed.abs() <= 9_007_199_254_740_991.0;
        if safe && parsed >= 0.0 && parsed > MAX_RESPONSE_BODY_BYTES as f64 {
            return Err(exceeds());
        }
    }
    if response.body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err(exceeds());
    }
    let text = String::from_utf8_lossy(&response.body);
    Ok(text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_string())
}

/// `JSON.parse` (JavaScriptCore semantics: correctly rounded numbers, last duplicate key wins, JS key order).
pub(super) fn parse_json(text: &str) -> Option<Json> {
    use crate::stdlib::json::Parsed;
    fn convert(value: Parsed) -> Json {
        match value {
            Parsed::Null => Json::Null,
            Parsed::Bool(b) => Json::Bool(b),
            Parsed::Number(n) => crate::data::json_number(n),
            Parsed::String(s) => Json::String(s.to_rust()),
            Parsed::Array(items) => Json::Array(items.into_iter().map(convert).collect()),
            Parsed::Object(entries) => Json::Object(js_ordered(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.to_rust(), convert(v)))
                    .collect(),
            )),
        }
    }
    crate::stdlib::json::parse_json(&crate::value::JsStr::from(text))
        .ok()
        .map(convert)
}

/// JSON objects in JS property order.
pub(super) fn js_ordered_json(value: Json) -> Json {
    match value {
        Json::Object(map) => Json::Object(js_ordered(
            map.into_iter()
                .map(|(k, v)| (k, js_ordered_json(v)))
                .collect(),
        )),
        Json::Array(items) => Json::Array(items.into_iter().map(js_ordered_json).collect()),
        other => other,
    }
}

pub(super) fn truncate_units(text: &str, max: usize) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return None;
    }
    Some(String::from_utf16_lossy(&units[..max]))
}
