//! Responses request body assembly: conversation, generation options and tool choice ([`body_fields`]).

use super::lower::{ToolChangesFn, lower_messages};
use super::tools::{lower_tool_choice, lower_tools, named_tool};
use super::{Adapter, Fields};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::openai_freeform as freeform;
use crate::protocols::openai_freeform::Custom;
use crate::protocols::options::ResponsesOptions;
use crate::protocols::shared::{flatten_tool_request, prompt_cache_key};
use crate::protocols::{options, shared};
use crate::types::LLMRequest;
use indexmap::IndexMap;
use serde_json::{Value, json};

/// `lowerConversation`: `model` and `input`. The system prompt leads `input` as a developer message (2.3.2):
/// GPT-6.2 models never cache top-level `instructions`.
pub fn lower_conversation(request: &LLMRequest, adapter: &Adapter) -> Result<Fields, AIError> {
    lower_conversation_with_updates(request, adapter, None)
}

pub fn lower_conversation_with_updates(
    request: &LLMRequest,
    adapter: &Adapter,
    changes: Option<&mut ToolChangesFn<'_>>,
) -> Result<Fields, AIError> {
    let system = shared::join_text(request.system.iter().map(|p| p.text.as_str()));
    let mut input = Vec::new();
    if !system.is_empty() {
        input.push(json!({"type": "message", "role": "developer", "content": system}));
    }
    input.extend(lower_messages(request, adapter, changes)?);
    let mut f = Fields::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert("input".into(), Some(Value::Array(input)));
    Ok(f)
}

pub fn resolve_parallel_tool_calls(
    request: &LLMRequest,
    options: &ResponsesOptions,
) -> Option<bool> {
    options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(|c| c.disable_parallel_tool_use)
            .map(|d| !d)
    })
}

/// `lowerGeneration`.
pub fn lower_generation(request: &LLMRequest, options: &ResponsesOptions, f: &mut Fields) {
    let generation = request.generation_options();
    let cache_key = prompt_cache_key(request);
    let parallel = resolve_parallel_tool_calls(request, &options::resolve(request));
    f.insert("stream".into(), Some(json!(true)));
    f.insert("max_output_tokens".into(), generation.max_tokens.map(num));
    f.insert("temperature".into(), generation.temperature.map(num));
    f.insert("top_p".into(), generation.top_p.map(num));
    f.insert(
        "presence_penalty".into(),
        generation.presence_penalty.map(num),
    );
    f.insert(
        "frequency_penalty".into(),
        generation.frequency_penalty.map(num),
    );
    if let Some(store) = options.store {
        f.insert("store".into(), Some(json!(store)));
    }
    if let Some(m) = &options.metadata {
        f.insert("metadata".into(), Some(Value::Object(m.clone())));
    }
    if let Some(s) = options.safety_identifier.as_ref().filter(|s| !s.is_empty()) {
        f.insert("safety_identifier".into(), Some(json!(s)));
    }
    if let Some(Some(o)) = options.include_obfuscation {
        f.insert(
            "stream_options".into(),
            Some(json!({"include_obfuscation": o})),
        );
    }
    if let Some(t) = options.top_logprobs {
        f.insert("top_logprobs".into(), Some(json!(t)));
    }
    if let Some(k) = cache_key.filter(|k| !k.is_empty()) {
        f.insert("prompt_cache_key".into(), Some(json!(k)));
    }
    if let Some(i) = &options.include {
        f.insert("include".into(), Some(Value::Array(i.clone())));
    }
    let effort = options.reasoning_effort.clone().filter(|e| !e.is_empty());
    let summary = options.reasoning_summary.clone().filter(|e| !e.is_empty());
    if effort.is_some() || summary.is_some() {
        let mut r = Object::new();
        if let Some(e) = effort {
            r.insert("effort".into(), json!(e));
        }
        if let Some(s) = summary {
            r.insert("summary".into(), json!(s));
        }
        f.insert("reasoning".into(), Some(Value::Object(r)));
    }
    if let Some(v) = options.text_verbosity.as_ref().filter(|s| !s.is_empty()) {
        f.insert("text".into(), Some(json!({"verbosity": v})));
    }
    if let Some(s) = options.service_tier.as_ref().filter(|s| !s.is_empty()) {
        f.insert("service_tier".into(), Some(json!(s)));
    }
    if let Some(m) = options.max_tool_calls {
        f.insert("max_tool_calls".into(), Some(json!(m)));
    }
    if let Some(p) = parallel {
        f.insert("parallel_tool_calls".into(), Some(json!(p)));
    }
    if let Some(t) = options.truncation.as_ref().filter(|s| !s.is_empty()) {
        f.insert("truncation".into(), Some(json!(t)));
    }
}

pub fn allowed_tool_choice(
    options: &ResponsesOptions,
    custom: &IndexMap<String, Custom>,
) -> Option<Value> {
    let allowed = options.allowed_tools.as_ref()?;
    Some(json!({
        "type": "allowed_tools",
        "mode": allowed.mode,
        "tools": allowed.tool_names.iter().map(|n| named_tool(n, custom)).collect::<Vec<_>>(),
    }))
}

/// `fromRequestWithAdapter`.
pub fn body_fields(request: &LLMRequest, adapter: &Adapter) -> Result<Fields, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let (tools, projected) = flatten_tool_request(request);
    let mut f = lower_conversation(&projected, adapter)?;
    let options = options::resolve(request);
    let custom = freeform::tools(request);
    lower_generation(request, &options, &mut f);
    f.insert(
        "tools".into(),
        if tools.is_empty() {
            None
        } else {
            Some(Value::Array(lower_tools(&tools, adapter, &custom)?))
        },
    );
    let choice = match allowed_tool_choice(&options, &custom) {
        Some(c) => Some(c),
        None => request
            .tool_choice
            .as_ref()
            .map(|c| lower_tool_choice(adapter.name, c, &custom))
            .transpose()?,
    };
    f.insert("tool_choice".into(), choice);
    Ok(f)
}
