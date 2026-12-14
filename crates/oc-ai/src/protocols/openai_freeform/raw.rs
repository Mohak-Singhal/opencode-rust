//! Raw-text wire encoding, parsing and streaming settlement of freeform tool calls.

use super::{Custom, PREFIX};
use crate::json::{Object, encode};
use crate::protocols::tool_stream::{StreamKey, ToolStream};
use crate::types::{LLMEvent, ProviderMetadata};
use indexmap::IndexMap;
use serde_json::{Value, json};

/// Replay raw input, preserving the original options header only when its decoded fields are unchanged.
pub fn to_raw(custom: &Custom, input: &Value) -> String {
    to_raw_with_header(custom, input, None)
}

pub fn to_raw_with_header(custom: &Custom, input: &Value, header: Option<&str>) -> String {
    let Some(object) = input.as_object() else {
        return if input.is_null() {
            "{}".into()
        } else {
            encode(input)
        };
    };
    let Some(value) = object.get(&custom.field).and_then(Value::as_str) else {
        return encode(input);
    };
    let Some(options) = &custom.options else {
        return value.to_string();
    };
    let picked: Object = options
        .fields
        .iter()
        .filter_map(|f| object.get(&f.name).map(|v| (f.name.clone(), v.clone())))
        .collect();
    if picked.is_empty() {
        return value.to_string();
    }
    let saved = header
        .filter(|h| h.starts_with(PREFIX))
        .and_then(|h| serde_json::from_str::<Value>(&h[PREFIX.len()..]).ok())
        .and_then(|v| v.as_object().cloned());
    let same = saved.as_ref().is_some_and(|obj| {
        let selected: Object = options
            .fields
            .iter()
            .filter_map(|f| obj.get(&f.name).map(|v| (f.name.clone(), v.clone())))
            .collect();
        selected == picked
    });
    format!(
        "{}\n{}",
        if same {
            header.expect("same implies header is Some").to_string()
        } else {
            format!("{PREFIX} {}", encode(&Value::Object(picked)))
        },
        value
    )
}

/// Parse one raw custom input. The tool schema validates option types and required fields later.
pub fn parse(custom: Option<&Custom>, raw: &str) -> (String, Option<String>) {
    let Some(custom) = custom else {
        return (encode(&json!({"input":raw})), None);
    };
    let Some(index) = raw.find('\n') else {
        return (encode(&json!({custom.field.clone(): raw})), None);
    };
    if custom.options.is_none() || !raw.starts_with(PREFIX) {
        return (encode(&json!({custom.field.clone(): raw})), None);
    }
    let header = &raw[..index];
    let Some(mut options) = serde_json::from_str::<Value>(&header[PREFIX.len()..])
        .ok()
        .and_then(|v| v.as_object().cloned())
    else {
        return (raw.to_string(), None);
    };
    options.insert(custom.field.clone(), json!(&raw[index + 1..]));
    (encode(&Value::Object(options)), Some(header.to_string()))
}

fn field(custom: Option<&Custom>) -> &str {
    custom.map(|c| c.field.as_str()).unwrap_or("input")
}

/// JSON arguments for a raw call. A call to an undeclared custom tool fills `input`.
pub fn from_raw(custom: Option<&Custom>, raw: &str) -> String {
    parse(custom, raw).0
}

// Streamed raw text is re-encoded as JSON-argument fragments, so the tool-input events match a JSON tool's.

/// The opening fragment, `{"field":"`, followed by the escaped first text.
pub fn stream_start(custom: Option<&Custom>, raw: &str) -> String {
    format!(
        "{{{}:\"{}",
        encode(&json!(field(custom))),
        stream_delta(raw)
    )
}

/// One raw chunk as the inside of a JSON string.
pub fn stream_delta(raw: &str) -> String {
    let encoded = encode(&json!(raw));
    encoded[1..encoded.len() - 1].to_string()
}

const STREAM_END: &str = "\"}";

/// Close the JSON fragment of each open custom call. With a `final` raw input, a call only closes when its fragments
/// decode to it, so an authoritative final input that disagrees replaces the streamed one instead.
pub fn close(
    tools: &mut ToolStream,
    keys: &[StreamKey],
    final_input: Option<(Option<&Custom>, &str)>,
    events: &mut Vec<LLMEvent>,
) {
    for key in keys {
        let Some(pending) = tools.get(key) else {
            continue;
        };
        if let Some((custom, raw)) = final_input {
            let streamed = serde_json::from_str::<Value>(&format!("{}{STREAM_END}", pending.input))
                .ok()
                .filter(Value::is_object);
            let value = streamed.as_ref().and_then(|s| s.get(field(custom)));
            if value.and_then(Value::as_str) != Some(raw) {
                continue;
            }
        }
        tools.append(key.clone(), STREAM_END, events);
    }
}

/// Settle streamed raw custom arguments into their canonical JSON input and store
/// the exact header for replay after the closing fragment has been emitted.
pub fn settle(
    tools: &mut ToolStream,
    keys: &[StreamKey],
    custom: &IndexMap<String, Custom>,
    metadata_key: &str,
) {
    for key in keys {
        let Some(pending) = tools.tools.get_mut(key) else {
            continue;
        };
        let Some(definition) = custom.get(&pending.name) else {
            continue;
        };
        let Some(raw) = serde_json::from_str::<Value>(&pending.input)
            .ok()
            .and_then(|value| {
                value
                    .get(&definition.field)
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        else {
            continue;
        };
        let (input, header) = parse(Some(definition), &raw);
        pending.input = input;
        if let Some(header) = header {
            let metadata = pending.provider_metadata.get_or_insert_with(Object::new);
            let mut inner = metadata
                .get(metadata_key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            inner.insert("header".into(), json!(header));
            metadata.insert(metadata_key.to_owned(), Value::Object(inner));
        }
    }
}

/// Provider metadata marking a call that arrived as a custom tool call.
pub fn metadata(item_id: &str, custom: bool) -> Value {
    if custom {
        json!({"itemId": item_id, "custom": true})
    } else {
        json!({"itemId": item_id})
    }
}

/// Whether a replayed call keeps its item id: only when it goes out as the type it arrived as, since OpenAI item ids
/// name their type (`fc_`, `ctc_`). The `call_id` always survives.
pub fn keeps_item_id(
    provider_metadata: Option<&ProviderMetadata>,
    key: &str,
    custom: bool,
) -> bool {
    let arrived_custom = provider_metadata
        .and_then(|pm| pm.get(key))
        .and_then(|m| m.get("custom"))
        == Some(&Value::Bool(true));
    arrived_custom == custom
}
