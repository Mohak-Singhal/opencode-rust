//! Request body assembly and the `anthropic-beta` header set the body requires.

use super::lower::{
    apply_thinking_binding_default, cache_control, fit_thinking, lower_messages, lower_tool_choice,
    text_block, thinking_off_obj, with_cc,
};
use super::options::decode_options;
use super::{BREAKPOINT_CAP, DEFAULT_MAX_TOKENS, Fields};
use crate::compile::resolve_effort_updates;
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared;
use crate::protocols::shared::{Breakpoints, THINKING_BINDING_BETA, flatten_tool_request};
use crate::route::{Headers, Route};
use crate::types::{LLMRequest, SystemPart};
use serde_json::{Value, json};

/// Lower a request into ordered body fields.
pub fn body_fields(request: &LLMRequest) -> Result<Fields, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let options = decode_options(request.provider_options.as_ref())?;
    let (messages_after_updates, effort) = resolve_effort_updates(
        request,
        options
            .effort
            .clone()
            .or_else(|| options.output_effort.clone()),
    );
    let mut updated = request.clone();
    updated.messages = messages_after_updates;
    let generation = request.generation_options();
    let mut bp = Breakpoints::new(BREAKPOINT_CAP);
    let (tools_flat, flattened) = flatten_tool_request(&updated);
    let tools: Option<Vec<Value>> = if tools_flat.is_empty() {
        None
    } else {
        Some(
            tools_flat
                .iter()
                .map(|t| {
                    let mut o = Object::new();
                    o.insert("name".into(), json!(t.name));
                    o.insert("description".into(), json!(t.description));
                    o.insert("input_schema".into(), Value::Object(t.input_schema.clone()));
                    with_cc(o, cache_control(&mut bp, t.cache.as_ref()))
                })
                .collect(),
        )
    };
    let tool_choice = match (&tools, &request.tool_choice) {
        (Some(_), Some(choice)) => Some(lower_tool_choice(choice)?),
        _ => None,
    };
    let system_parts: Vec<&SystemPart> = request
        .system
        .iter()
        .filter(|p| !p.text.is_empty())
        .collect();
    let system = if system_parts.is_empty() {
        None
    } else {
        Some(Value::Array(
            system_parts
                .iter()
                .map(|p| text_block(&p.text, cache_control(&mut bp, p.cache.as_ref())))
                .collect(),
        ))
    };
    let messages = lower_messages(&flattened, &mut bp)?;
    if bp.dropped > 0 {
        tracing::warn!(
            "Anthropic Messages: dropped {} cache breakpoint(s); the API allows at most {} per request.",
            bp.dropped,
            BREAKPOINT_CAP
        );
    }
    let output_config = if effort.is_none() && options.output_format.is_none() {
        None
    } else {
        let mut o = Object::new();
        if let Some(e) = &effort {
            o.insert("effort".into(), json!(e));
        }
        if let Some(f) = &options.output_format {
            o.insert("format".into(), f.clone());
        }
        Some(Value::Object(o))
    };
    let max_tokens = generation.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    let thinking =
        apply_thinking_binding_default(request, fit_thinking(options.thinking.clone(), max_tokens));
    let mut f = Fields::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert("system".into(), system);
    f.insert("messages".into(), Some(Value::Array(messages)));
    f.insert("tools".into(), tools.map(Value::Array));
    f.insert("tool_choice".into(), tool_choice);
    f.insert("stream".into(), Some(json!(true)));
    f.insert("max_tokens".into(), Some(num(max_tokens)));
    f.insert("temperature".into(), generation.temperature.map(num));
    f.insert("top_p".into(), generation.top_p.map(num));
    f.insert("top_k".into(), generation.top_k.map(num));
    f.insert(
        "stop_sequences".into(),
        generation.stop.clone().map(|s| json!(s)),
    );
    f.insert("thinking".into(), thinking.map(Value::Object));
    f.insert("output_config".into(), output_config);
    f.insert("cache_control".into(), options.cache_control.clone());
    f.insert("container".into(), options.container.clone());
    f.insert("inference_geo".into(), options.inference_geo.clone());
    f.insert("metadata".into(), options.metadata.clone());
    f.insert("service_tier".into(), options.service_tier.clone());
    f.insert("speed".into(), options.speed.clone());
    if let Some(cm) = options.context_management {
        f.insert("context_management".into(), Some(cm));
    }
    Ok(f)
}

/// Betas required by a body (`requiredBetaHeaders`).
pub fn required_betas(body: &Value) -> Vec<&'static str> {
    let mut betas = vec!["interleaved-thinking-2025-05-14"];
    let requests_compaction = body
        .get("context_management")
        .and_then(|c| c.get("edits"))
        .and_then(Value::as_array)
        .map(|e| !e.is_empty())
        .unwrap_or(false);
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let replays = messages.iter().any(|m| {
        m.get("content")
            .and_then(Value::as_array)
            .map(|c| {
                c.iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("compaction"))
            })
            .unwrap_or(false)
    });
    if requests_compaction || replays {
        betas.push("compact-2026-01-12");
    }
    if messages.iter().any(|m| {
        m.get("role").and_then(Value::as_str) == Some("system") && m.get("output_config").is_some()
    }) {
        betas.push("mid-conversation-output-config-2026-07-01");
    }
    // Opus 5.5 accepts `speed` without this header; earlier fast-mode models reject `speed` without it.
    if body.get("speed").is_some_and(|s| !s.is_null()) {
        betas.push("fast-mode-2026-02-01");
    }
    if let Some(t) = body.get("thinking").and_then(Value::as_object)
        && !thinking_off_obj(t)
        && t.get("block_binding").is_some()
    {
        betas.push(THINKING_BINDING_BETA);
    }
    betas
}

/// Merge required betas into an existing `anthropic-beta` header.
pub fn merge_beta_header(headers: &mut Headers, betas: &[&str]) {
    if betas.is_empty() {
        return;
    }
    let mut all: Vec<String> = headers
        .get("anthropic-beta")
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    for b in betas {
        if !all.iter().any(|x| x == b) {
            all.push(b.to_string());
        }
    }
    let mut dedup: Vec<String> = vec![];
    for b in all {
        if !dedup.contains(&b) {
            dedup.push(b);
        }
    }
    headers.insert("anthropic-beta".into(), dedup.join(","));
}

/// Add the Anthropic beta transport hook to a route.
pub fn beta_prepare_headers(route: Route) -> Route {
    route.prepare_headers(|_, body, headers| merge_beta_header(headers, &required_betas(body)))
}

// ---------------------------------------------------------------------------------------------
// Protocols
// ---------------------------------------------------------------------------------------------
