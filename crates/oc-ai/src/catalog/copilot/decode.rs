//! Decoding of the live Copilot `/models` list with effect Schema semantics.

use super::{Prices, RemoteModel, Snapshot};
use crate::json::Object;
use serde_json::Value;

// ------------------------------------------------------------------------------------------------
// Decoding (effect Schema semantics: unknown keys are ignored, an optional key may be absent but not
// null, and any mistyped field rejects the whole entry)
// ------------------------------------------------------------------------------------------------

/// Optional field: absent → `Some(None)`, present with the right type → `Some(Some(v))`, else `None`.
fn optional<T>(
    object: &Object,
    key: &str,
    decode: impl Fn(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => decode(value).map(Some),
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(String::from)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn boolean(value: &Value) -> Option<bool> {
    value.as_bool()
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value.as_array()?.iter().map(string).collect()
}

fn object(value: &Value) -> Option<&Object> {
    value.as_object()
}

fn decode_prices(value: &Value) -> Option<Prices> {
    let prices = object(value)?;
    let default = object(prices.get("default")?)?;
    Some(Prices {
        batch_size: number(prices.get("batch_size")?)?,
        cache_price: optional(default, "cache_price", number)?,
        cache_read_price: optional(default, "cache_read_price", number)?,
        input_price: number(default.get("input_price")?)?,
        output_price: number(default.get("output_price")?)?,
    })
}

/// `decodeModel`: one `/models` entry, `None` when it does not match the schema.
pub fn decode_model(value: &Value) -> Option<RemoteModel> {
    let raw = object(value)?;
    let policy_state = match optional(raw, "policy", |v| object(v).cloned())? {
        Some(policy) => optional(&policy, "state", string)?,
        None => None,
    };
    let (auto_discount, prices) = match optional(raw, "billing", |v| object(v).cloned())? {
        Some(billing) => (
            optional(&billing, "auto_discount", number)?,
            optional(&billing, "token_prices", decode_prices)?,
        ),
        None => (None, None),
    };
    let capabilities = object(raw.get("capabilities")?)?;
    let capability_type = optional(capabilities, "type", string)?;
    let family = string(capabilities.get("family")?)?;
    let mut model = RemoteModel {
        model_picker_enabled: boolean(raw.get("model_picker_enabled")?)?,
        is_chat_fallback: optional(raw, "is_chat_fallback", boolean)?,
        id: string(raw.get("id")?)?,
        name: string(raw.get("name")?)?,
        version: string(raw.get("version")?)?,
        supported_endpoints: optional(raw, "supported_endpoints", strings)?,
        policy_state,
        capability_type,
        auto_discount,
        prices,
        family,
        max_context_window_tokens: None,
        max_output_tokens: None,
        max_prompt_tokens: None,
        vision_media_types: None,
        adaptive_thinking: None,
        max_thinking_budget: None,
        reasoning_effort: None,
        tool_calls: None,
        vision: None,
    };
    if let Some(limits) = optional(capabilities, "limits", |v| object(v).cloned())? {
        model.max_context_window_tokens = optional(&limits, "max_context_window_tokens", number)?;
        model.max_output_tokens = optional(&limits, "max_output_tokens", number)?;
        model.max_prompt_tokens = optional(&limits, "max_prompt_tokens", number)?;
        if let Some(vision) = optional(&limits, "vision", |v| object(v).cloned())? {
            number(vision.get("max_prompt_image_size")?)?;
            number(vision.get("max_prompt_images")?)?;
            model.vision_media_types = Some(strings(vision.get("supported_media_types")?)?);
        }
    }
    let supports = object(capabilities.get("supports")?)?;
    model.adaptive_thinking = optional(supports, "adaptive_thinking", boolean)?;
    model.max_thinking_budget = optional(supports, "max_thinking_budget", number)?;
    optional(supports, "min_thinking_budget", number)?;
    model.reasoning_effort = optional(supports, "reasoning_effort", strings)?;
    optional(supports, "streaming", boolean)?;
    optional(supports, "structured_outputs", boolean)?;
    model.tool_calls = optional(supports, "tool_calls", boolean)?;
    model.vision = optional(supports, "vision", boolean)?;
    Some(model)
}

/// `isChat`: any model whose `capabilities.type` is not `"image"` (#72762).
pub fn is_chat(model: &RemoteModel) -> bool {
    model.capability_type.as_deref() != Some("image")
}

/// `usableImage`: not disabled by policy, `capabilities.type === "image"`, and supports `/v1/images/generations`.
pub fn usable_image(model: &RemoteModel) -> bool {
    model.policy_state.as_deref() != Some("disabled")
        && model.capability_type.as_deref() == Some("image")
        && model
            .supported_endpoints
            .as_deref()
            .is_some_and(|e| e.iter().any(|x| x == "/v1/images/generations"))
}

/// `usableChat`: not disabled by policy, non-image, with output and prompt limits and a tool-call flag.
pub fn usable_chat(model: &RemoteModel) -> bool {
    model.policy_state.as_deref() != Some("disabled")
        && is_chat(model)
        && model.max_output_tokens.is_some()
        && model.max_prompt_tokens.is_some()
        && model.tool_calls.is_some()
}

/// `usable`: either a usable image model or a usable chat model (#72762).
pub fn usable(model: &RemoteModel) -> bool {
    usable_image(model) || usable_chat(model)
}

/// `load`'s decoding of a `/models` answer: `{data: unknown[]}` (else an error), keeping usable entries.
pub fn decode_snapshot(body: &Value) -> Result<Snapshot, String> {
    let data = body
        .as_object()
        .and_then(|o| o.get("data"))
        .and_then(Value::as_array)
        .ok_or_else(|| "Expected { readonly data: ReadonlyArray<unknown> }".to_string())?;
    let mut snapshot = Snapshot::new();
    for raw in data {
        if let Some(model) = decode_model(raw).filter(usable) {
            snapshot.insert(model.id.clone(), model);
        }
    }
    Ok(snapshot)
}
