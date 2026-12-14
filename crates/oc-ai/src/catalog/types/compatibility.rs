//! Model compatibility derivation from interleaved reasoning fields and provider settings.

use super::model::Capabilities;
use crate::types::Compatibility;
use serde_json::Value;

/// `Model.supportsText`: empty modality lists count as text.
pub fn supports_text(capabilities: &Capabilities) -> bool {
    let text = |items: &[String]| items.is_empty() || items.iter().any(|i| i.starts_with("text"));
    text(&capabilities.input) && text(&capabilities.output)
}

/// `Model.compatibility(interleaved)`: a string or `{field}` names the reasoning field.
pub fn compatibility_from_interleaved(input: &Value) -> Option<Compatibility> {
    let field = match input {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => match o.get("field") {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }?;
    Some(Compatibility {
        reasoning_field: Some(field),
        ..Default::default()
    })
}

/// Keep only the catalog-level `Model.Compatibility` fields (schema decoding drops the rest).
pub fn catalog_compatibility(input: &Compatibility) -> Compatibility {
    Compatibility {
        reasoning_field: input.reasoning_field.clone(),
        require_reasoning: input.require_reasoning,
        max_tokens_field: input.max_tokens_field.clone(),
        require_finish_reason: input.require_finish_reason,
        require_assistant_after_tool: input.require_assistant_after_tool,
        supports_prompt_cache_key: input.supports_prompt_cache_key,
        stream_usage: input.stream_usage,
        cache_format: input.cache_format.clone(),
        supports_thinking_block_binding: input.supports_thinking_block_binding,
        supports_effort_updates: input.supports_effort_updates,
        supports_system_updates: input.supports_system_updates,
        media_input: input.media_input.clone(),
        ..Default::default()
    }
}

/// `Provider.Compatibility`: the model compatibility without the model-version features.
pub fn provider_compatibility(input: &Compatibility) -> Compatibility {
    Compatibility {
        supports_thinking_block_binding: None,
        supports_effort_updates: None,
        supports_system_updates: None,
        ..catalog_compatibility(input)
    }
}

/// Decode a catalog `Model.Compatibility` JSON object (unknown keys dropped, invalid → `None`).
pub fn decode_compatibility(value: &Value) -> Option<Compatibility> {
    let decoded: Compatibility = serde_json::from_value(value.clone()).ok()?;
    Some(catalog_compatibility(&decoded))
}
