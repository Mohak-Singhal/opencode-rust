//! Chat Completions request body assembly ([`body_fields`]).

use super::lower::{Lowering, MISTRAL_FAMILIES, has_tool_history, lower_messages};
use super::{
    ChatOptions, Fields, NAME, RESERVED_REASONING_FIELDS, detect_max_tokens_field,
    detect_supports_store, detect_supports_strict_mode, detect_zai_tool_stream,
};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::openai_freeform as freeform;
use crate::protocols::shared::{
    CacheControl, ToolChoiceMode, flatten_tool_request, match_tool_choice, prompt_cache_key,
};
use crate::protocols::{options, shared};
use crate::types::{LLMRequest, ToolDefinition};
use serde_json::{Value, json};

fn lower_tool_definitions(
    tools_flat: &[ToolDefinition],
    has_history: bool,
    supports_strict: bool,
    l: &mut Lowering<'_>,
) -> Option<Value> {
    if tools_flat.is_empty() {
        if has_history { Some(json!([])) } else { None }
    } else {
        Some(Value::Array(
            tools_flat
                .iter()
                .map(|t| {
                    if let Some(custom) = l.custom.get(&t.name).cloned() {
                        let format = match freeform::grammar_for(&custom) {
                            Some(grammar) => json!({"type": "grammar", "grammar": grammar}),
                            None => json!({"type": "text"}),
                        };
                        let mut o = Object::new();
                        o.insert("type".into(), json!("custom"));
                        o.insert("custom".into(), json!({"name": t.name, "description": freeform::description(t, &custom), "format": format}));
                        if let Some(cc) = l.cache(t.cache.as_ref()) {
                            o.insert("cache_control".into(), cc);
                        }
                        return Value::Object(o);
                    }
                    let mut f = Object::new();
                    f.insert("name".into(), json!(t.name));
                    f.insert("description".into(), json!(t.description));
                    f.insert("parameters".into(), Value::Object(t.input_schema.clone()));
                    if supports_strict {
                        f.insert("strict".into(), json!(false));
                    }
                    let mut o = Object::new();
                    o.insert("type".into(), json!("function"));
                    o.insert("function".into(), Value::Object(f));
                    if let Some(cc) = l.cache(t.cache.as_ref()) {
                        o.insert("cache_control".into(), cc);
                    }
                    Value::Object(o)
                })
                .collect(),
        ))
    }
}

fn lower_tool_choice(
    request: &LLMRequest,
    active: bool,
    l: &Lowering<'_>,
) -> Result<Option<Value>, AIError> {
    Ok(match (&request.tool_choice, active) {
        (Some(choice), true) => Some(match match_tool_choice(NAME, choice)? {
            ToolChoiceMode::Auto => json!("auto"),
            ToolChoiceMode::None => json!("none"),
            ToolChoiceMode::Required => json!("required"),
            ToolChoiceMode::Tool(name) if l.custom.contains_key(&name) => {
                json!({"type": "custom", "custom": {"name": name}})
            }
            ToolChoiceMode::Tool(name) => json!({"type": "function", "function": {"name": name}}),
        }),
        _ => None,
    })
}

/// Build the ordered OpenAI Chat body fields.
pub fn body_fields(request: &LLMRequest, opts: &ChatOptions) -> Result<Fields, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let compat = request.compat();
    if let Some(field) = &compat.reasoning_field
        && RESERVED_REASONING_FIELDS.contains(&field.as_str())
    {
        return Err(AIError::invalid_request(format!(
            "OpenAI Chat reasoning field conflicts with reserved field {field}"
        )));
    }
    let generation = request.generation_options();
    let (tools_flat, flattened) = flatten_tool_request(request);
    let provider = request.model.provider.clone();
    let base_url = request.base_url();
    let max_tokens_field = compat
        .max_tokens_field
        .clone()
        .unwrap_or_else(|| detect_max_tokens_field(&provider, &base_url).into());
    let supports_store = compat
        .supports_store
        .unwrap_or_else(|| detect_supports_store(&provider, &base_url));
    let supports_usage = compat.stream_usage.unwrap_or(true);
    let supports_strict = compat
        .supports_strict_mode
        .unwrap_or_else(|| detect_supports_strict_mode(&provider, &base_url));
    let zai_tool_stream = compat
        .zai_tool_stream
        .unwrap_or_else(|| detect_zai_tool_stream(&provider, &base_url, &request.model.id));
    let has_history = has_tool_history(&request.messages);
    let active = !tools_flat.is_empty();
    let model_lower = request.model.id.to_lowercase();
    let mut l = Lowering {
        // Provider wrappers that pass their own marker writer keep it; otherwise a declared cache
        // format adds one.
        cc: if opts.cache_control || compat.cache_format.is_some() {
            Some(CacheControl::default())
        } else {
            None
        },
        key: request.metadata_key(),
        custom: freeform::tools(request),
        mistral: MISTRAL_FAMILIES.iter().any(|f| model_lower.contains(f)),
        model_lower,
        request,
    };
    let messages = lower_messages(&flattened, &mut l, opts.assistant.as_ref())?;
    let tools = lower_tool_definitions(&tools_flat, has_history, supports_strict, &mut l);
    let tool_choice = lower_tool_choice(request, active, &l)?;
    let mut f = Fields::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert("messages".into(), Some(Value::Array(messages)));
    f.insert("tools".into(), tools);
    f.insert("tool_choice".into(), tool_choice);
    f.insert("stream".into(), Some(json!(true)));
    if supports_usage {
        f.insert(
            "stream_options".into(),
            Some(json!({"include_usage": true})),
        );
    }
    if zai_tool_stream && active {
        f.insert("tool_stream".into(), Some(json!(true)));
    }
    let field = if max_tokens_field == "max_completion_tokens" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    f.insert(field.into(), generation.max_tokens.map(num));
    f.insert("temperature".into(), generation.temperature.map(num));
    f.insert("top_p".into(), generation.top_p.map(num));
    f.insert(
        "frequency_penalty".into(),
        generation.frequency_penalty.map(num),
    );
    f.insert(
        "presence_penalty".into(),
        generation.presence_penalty.map(num),
    );
    f.insert("seed".into(), generation.seed.map(num));
    f.insert("stop".into(), generation.stop.clone().map(|s| json!(s)));
    let po = options::resolve(request);
    if supports_store {
        f.insert("store".into(), Some(json!(po.store.unwrap_or(false))));
    }
    if compat.supports_prompt_cache_key.unwrap_or(false)
        && let Some(key) = prompt_cache_key(request).filter(|k| !k.is_empty())
    {
        f.insert("prompt_cache_key".into(), Some(json!(key)));
    }
    // Inline markers carry the lifetime when the policy places them.
    if !crate::compile::places_markers(request)
        && let Some((key, value)) =
            crate::compile::openai_request_ttl(crate::compile::request_ttl(request))
    {
        f.insert(key.into(), Some(value));
    }
    // OpenAI rejects `parallel_tool_calls` unless tools are present.
    let parallel = if active {
        crate::protocols::open_responses::resolve_parallel_tool_calls(request, &po)
    } else {
        None
    };
    if let Some(effort) = po.reasoning_effort.filter(|e| !e.is_empty()) {
        f.insert("reasoning_effort".into(), Some(json!(effort)));
    }
    if let Some(verbosity) = po.text_verbosity.filter(|v| !v.is_empty()) {
        f.insert("verbosity".into(), Some(json!(verbosity)));
    }
    if let Some(tier) = po.service_tier.filter(|t| !t.is_empty()) {
        f.insert("service_tier".into(), Some(json!(tier)));
    }
    if let Some(parallel) = parallel {
        f.insert("parallel_tool_calls".into(), Some(json!(parallel)));
    }
    if let Some(metadata) = po.metadata {
        f.insert("metadata".into(), Some(Value::Object(metadata)));
    }
    if let Some(id) = po.safety_identifier.filter(|s| !s.is_empty()) {
        f.insert("safety_identifier".into(), Some(json!(id)));
    }
    Ok(f)
}
