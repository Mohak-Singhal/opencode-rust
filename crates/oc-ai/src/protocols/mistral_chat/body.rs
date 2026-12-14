//! Mistral chat request body fields.

use super::NAME;
use super::lower::lower_messages;
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared::{self, ToolChoiceMode, flatten_tool_request, match_tool_choice};
use crate::types::*;
use indexmap::IndexMap;
use serde_json::{Value, json};

fn opt(
    request: &LLMRequest,
    key: &str,
    check: fn(&Value) -> bool,
) -> Result<Option<Value>, AIError> {
    match request.po(key) {
        None => Ok(None),
        Some(v) if check(v) => Ok(Some(v.clone())),
        Some(_) => Err(AIError::invalid_request(format!(
            "Invalid Mistral Chat provider option `{key}`"
        ))),
    }
}

/// Ordered Mistral body fields.
pub fn body_fields(request: &LLMRequest) -> Result<IndexMap<String, Option<Value>>, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let safe_prompt = opt(request, "safePrompt", Value::is_boolean)?;
    let image_limit = opt(request, "documentImageLimit", Value::is_number)?;
    let page_limit = opt(request, "documentPageLimit", Value::is_number)?;
    let parallel = opt(request, "parallelToolCalls", Value::is_boolean)?;
    let effort = opt(request, "reasoningEffort", Value::is_string)?;
    let prompt_mode = opt(request, "promptMode", |v| v.as_str() == Some("reasoning"))?;
    let cache_key = opt(request, "promptCacheKey", Value::is_string)?;
    if let Some(c) = &request.tool_choice
        && c.kind == ToolChoiceType::Tool
        && c.name.as_deref().map(|n| n.is_empty()).unwrap_or(true)
    {
        return Err(AIError::invalid_request(
            "Mistral Chat tool choice requires a tool name",
        ));
    }
    if effort.is_some() && prompt_mode.is_some() {
        return Err(AIError::invalid_request(
            "Mistral Chat reasoningEffort and promptMode provider options are mutually exclusive",
        ));
    }
    let tool_choice = match &request.tool_choice {
        None => None,
        Some(c) => Some(match match_tool_choice(NAME, c)? {
            ToolChoiceMode::Auto => json!("auto"),
            ToolChoiceMode::None => json!("none"),
            ToolChoiceMode::Required => json!("any"),
            ToolChoiceMode::Tool(name) => json!({"type": "function", "function": {"name": name}}),
        }),
    };
    let (tools, flattened) = flatten_tool_request(request);
    let g = request.generation_options();
    let mut f = IndexMap::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert(
        "messages".into(),
        Some(Value::Array(lower_messages(&flattened)?)),
    );
    f.insert(
        "tools".into(),
        if tools.is_empty() {
            None
        } else {
            Some(Value::Array(
                tools
                    .iter()
                    .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": Value::Object(t.input_schema.clone()), "strict": false}}))
                    .collect(),
            ))
        },
    );
    f.insert("tool_choice".into(), tool_choice);
    f.insert("stream".into(), Some(json!(true)));
    f.insert("max_tokens".into(), g.max_tokens.map(num));
    f.insert("random_seed".into(), g.seed.map(num));
    f.insert("temperature".into(), g.temperature.map(num));
    f.insert("top_p".into(), g.top_p.map(num));
    f.insert("frequency_penalty".into(), g.frequency_penalty.map(num));
    f.insert("presence_penalty".into(), g.presence_penalty.map(num));
    f.insert("stop".into(), g.stop.clone().map(|s| json!(s)));
    let sends = crate::protocols::shared::sends_prompt_cache_key(request);
    f.insert(
        "prompt_cache_key".into(),
        if sends {
            cache_key.or_else(|| request.prompt_cache_key.clone().map(Value::String))
        } else {
            None
        },
    );
    f.insert("safe_prompt".into(), safe_prompt);
    f.insert("document_image_limit".into(), image_limit);
    f.insert("document_page_limit".into(), page_limit);
    let parallel = parallel.or_else(|| {
        if request
            .tool_choice
            .as_ref()
            .and_then(|c| c.disable_parallel_tool_use)
            == Some(true)
        {
            Some(json!(false))
        } else {
            None
        }
    });
    f.insert("parallel_tool_calls".into(), parallel);
    f.insert("reasoning_effort".into(), effort);
    f.insert("prompt_mode".into(), prompt_mode);
    Ok(f)
}
