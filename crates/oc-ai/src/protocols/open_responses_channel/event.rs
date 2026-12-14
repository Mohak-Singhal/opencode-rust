//! Request framing and event validation for Open Responses WebSocket frames.

use crate::error::AIError;
use crate::json::{Object, js_number_string};
use serde_json::{Map, Value};

/// `message(body)`: drop the HTTP-only fields and tag the request `response.create` (the tag first).
pub fn create_request(body: &Value) -> Result<Object, AIError> {
    let Value::Object(body) = body else {
        return Err(AIError::invalid_request(
            "Open Responses WebSocket body must be a JSON object",
        ));
    };
    let mut out = Map::new();
    out.insert("type".into(), Value::String("response.create".into()));
    for (key, value) in body {
        if matches!(
            key.as_str(),
            "stream" | "stream_options" | "background" | "type"
        ) {
            continue;
        }
        out.insert(key.clone(), value.clone());
    }
    Ok(out)
}

pub(super) fn event_error(route: &str, message: impl Into<String>, frame: &str) -> AIError {
    AIError::invalid_output(route, message).with_body(frame)
}

/// `OpenResponses.decodeChannelEvent`: one JSON frame through the event schema; an untyped frame
/// reads as an `error` event when it carries one and is ignored otherwise. Returns `None` when the
/// frame is not an Open Responses event.
pub fn decode_channel_event(frame: &str) -> Option<Value> {
    let value = crate::protocols::open_responses::decode_event(serde_json::from_str(frame).ok()?);
    valid_event(&value).then_some(value)
}

fn optional(o: &Object, key: &str, check: fn(&Value) -> bool) -> bool {
    o.get(key).is_none_or(check)
}

fn optional_null(o: &Object, key: &str, check: fn(&Value) -> bool) -> bool {
    o.get(key).is_none_or(|v| v.is_null() || check(v))
}

fn valid_item(value: &Value) -> bool {
    let Value::Object(o) = value else {
        return false;
    };
    o.get("type").is_some_and(Value::is_string)
        && ["id", "call_id", "name", "namespace", "arguments"]
            .iter()
            .all(|k| optional(o, k, Value::is_string))
        && optional_null(o, "encrypted_content", Value::is_string)
}

fn valid_details(value: &Value, keys: &[&str]) -> bool {
    let Value::Object(o) = value else {
        return false;
    };
    keys.iter().all(|k| optional(o, k, Value::is_number))
}

fn valid_usage(value: &Value) -> bool {
    let Value::Object(o) = value else {
        return false;
    };
    ["input_tokens", "output_tokens", "total_tokens"]
        .iter()
        .all(|k| optional(o, k, Value::is_number))
        && o.get("input_tokens_details").is_none_or(|v| {
            v.is_null() || valid_details(v, &["cached_tokens", "cache_write_tokens"])
        })
        && o.get("output_tokens_details")
            .is_none_or(|v| v.is_null() || valid_details(v, &["reasoning_tokens"]))
}

/// The `OpenResponses.Event` schema checks (types of the fields the parser reads).
fn valid_event(value: &Value) -> bool {
    let Value::Object(o) = value else {
        return false;
    };
    if !o.get("type").is_some_and(Value::is_string) {
        return false;
    }
    let strings = ["delta", "arguments", "text", "item_id"]
        .iter()
        .all(|k| optional(o, k, Value::is_string));
    let numbers = ["output_index", "summary_index"]
        .iter()
        .all(|k| optional(o, k, Value::is_number));
    let item = o.get("item").is_none_or(|v| v.is_null() || valid_item(v));
    let response = o.get("response").is_none_or(|r| {
        let Value::Object(r) = r else { return false };
        optional(r, "id", Value::is_string)
            && optional_null(r, "service_tier", Value::is_string)
            && r.get("incomplete_details").is_none_or(|v| {
                v.is_null()
                    || v.as_object()
                        .is_some_and(|d| optional(d, "reason", Value::is_string))
            })
            && r.get("output").is_none_or(|v| {
                v.as_array()
                    .is_some_and(|items| items.iter().all(valid_item))
            })
            && r.get("usage").is_none_or(|v| v.is_null() || valid_usage(v))
    });
    strings && numbers && item && response
}

pub(super) fn event_type(event: &Value) -> &str {
    event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(super) fn response_id(event: &Value) -> Option<&str> {
    event
        .get("response")
        .and_then(|r| r.get("id"))
        .and_then(Value::as_str)
}

fn as_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(js_number_string(n)),
        _ => None,
    }
}

/// `OpenResponses.errorDetail(event).code`.
pub fn error_code(event: &Value) -> Option<String> {
    let raw = event
        .get("error")
        .filter(|v| !v.is_null())
        .or_else(|| event.get("response").and_then(|r| r.get("error")));
    let nested = match raw {
        Some(Value::Object(o)) => Some(o),
        _ => None,
    };
    as_text(event.get("code")).or_else(|| as_text(nested.and_then(|n| n.get("code"))))
}
