//! Converse provider-options decoding and request body assembly ([`body`]).

use super::lower::{CacheBudget, lower_messages};
use super::{CAP, MIN_THINKING_BUDGET, NAME};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared;
use crate::protocols::shared::{
    THINKING_BINDING_BETA, ToolChoiceMode, fit_thinking_budget, flatten_tool_request,
    match_tool_choice, supports_thinking_block_binding,
};
use crate::types::{GenerationOptions, LLMRequest, ToolDefinition};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};

static NOVA2: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\bamazon\.nova-2-").expect("constant regex pattern is valid"));

fn http_body_path<'a>(request: &'a LLMRequest, path: &[&str]) -> Option<&'a Value> {
    let body = request.http.as_ref()?.body.as_ref()?;
    let mut current = body.get(path[0])?;
    for k in &path[1..] {
        current = current.get(*k)?;
    }
    Some(current)
}

/// Decoded Bedrock Converse provider options (`Options`); unknown keys are ignored.
#[derive(Debug, Default)]
struct Options {
    thinking: Option<Thinking>,
    effort: Option<String>,
    service_tier: Option<String>,
    output_format: Option<Object>,
    guardrail: Option<Object>,
    request_metadata: Option<Object>,
}

#[derive(Debug)]
enum Thinking {
    Enabled(f64),
    /// `{type: "adaptive", display?}` or `{type: "disabled"}`, sent as decoded.
    Verbatim(Object),
}

fn option_error(key: &str) -> AIError {
    AIError::invalid_request(format!("Invalid Bedrock Converse provider option `{key}`"))
}

/// Picks the declared keys of a struct option: `required` must be strings, `optional` strings when present.
fn string_struct(
    value: &Value,
    key: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<Object, AIError> {
    let o = value.as_object().ok_or_else(|| option_error(key))?;
    let mut out = Object::new();
    for k in required {
        let v = o
            .get(*k)
            .filter(|v| v.is_string())
            .ok_or_else(|| option_error(key))?;
        out.insert((*k).into(), v.clone());
    }
    for k in optional {
        match o.get(*k) {
            None => {}
            Some(v) if v.is_string() => {
                out.insert((*k).into(), v.clone());
            }
            Some(_) => return Err(option_error(key)),
        }
    }
    Ok(out)
}

fn decode_options(request: &LLMRequest) -> Result<Options, AIError> {
    let mut out = Options::default();
    let string = |key: &str| -> Result<Option<String>, AIError> {
        match request.po(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(option_error(key)),
        }
    };
    if let Some(v) = request.po("thinking") {
        out.thinking = Some(match v.get("type").and_then(Value::as_str) {
            Some("enabled") => Thinking::Enabled(
                v.get("budgetTokens")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| option_error("thinking"))?,
            ),
            Some("adaptive") => {
                Thinking::Verbatim(string_struct(v, "thinking", &["type"], &["display"])?)
            }
            Some("disabled") => Thinking::Verbatim(string_struct(v, "thinking", &["type"], &[])?),
            _ => return Err(option_error("thinking")),
        });
    }
    out.effort = string("effort")?;
    out.service_tier = string("serviceTier")?;
    if let Some(v) = request.po("outputFormat") {
        let o = v.as_object().ok_or_else(|| option_error("outputFormat"))?;
        let schema = o
            .get("schema")
            .filter(|s| s.is_object())
            .ok_or_else(|| option_error("outputFormat"))?;
        let mut format = string_struct(v, "outputFormat", &["type"], &[])?;
        format.insert("schema".into(), schema.clone());
        format.extend(string_struct(
            v,
            "outputFormat",
            &[],
            &["name", "description"],
        )?);
        out.output_format = Some(format);
    }
    if let Some(v) = request.po("guardrail") {
        out.guardrail = Some(string_struct(
            v,
            "guardrail",
            &["identifier", "version"],
            &["trace", "streamProcessingMode"],
        )?);
    }
    if let Some(v) = request.po("requestMetadata") {
        let o = v
            .as_object()
            .filter(|o| o.values().all(Value::is_string))
            .ok_or_else(|| option_error("requestMetadata"))?;
        out.request_metadata = Some(o.clone());
    }
    Ok(out)
}

/// Claude 4.6+ pairs effort with adaptive thinking; earlier Claude models take effort beside a manual budget.
fn supports_adaptive_thinking(model_id: &str) -> bool {
    crate::protocols::shared::claude_version(model_id)
        .is_some_and(|v| v.major > 4 || (v.major == 4 && v.minor >= 6))
}

/// Reasoning effort, in the field each model family reads.
fn effort_fields(model_id: &str, effort: &str) -> (&'static str, Value) {
    if model_id.contains("anthropic") {
        return ("output_config", json!({"effort": effort}));
    }
    // gpt-oss takes the flat chat-completions spelling; newer OpenAI and xAI models take the Responses one.
    if model_id.contains("openai.gpt-oss") {
        return ("reasoning_effort", json!(effort));
    }
    if model_id.contains("openai.") || model_id.contains("xai.") {
        return ("reasoning", json!({"effort": effort}));
    }
    (
        "reasoningConfig",
        json!({"type": "enabled", "maxReasoningEffort": effort}),
    )
}

/// The `thinking` object for additionalModelRequestFields, with block binding when supported.
fn resolve_thinking(
    request: &LLMRequest,
    options: &Options,
    max_tokens: Option<f64>,
) -> Option<Object> {
    let mut thinking: Option<Object> = match &options.thinking {
        Some(Thinking::Enabled(budget)) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("enabled"));
            o.insert(
                "budget_tokens".into(),
                num(fit_thinking_budget(
                    *budget,
                    max_tokens,
                    MIN_THINKING_BUDGET,
                )),
            );
            Some(o)
        }
        Some(Thinking::Verbatim(o)) => Some(o.clone()),
        None if options.effort.is_some() && supports_adaptive_thinking(&request.model.id) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("adaptive"));
            Some(o)
        }
        None => None,
    };
    let disabled = thinking
        .as_ref()
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        == Some("disabled")
        || matches!(
            http_body_path(
                request,
                &["additionalModelRequestFields", "thinking", "type"]
            )
            .and_then(Value::as_str),
            Some("disabled" | "between_tools")
        );
    if !disabled && supports_thinking_block_binding(request) {
        let mut t = thinking.unwrap_or_else(|| {
            let mut o = Object::new();
            o.insert("type".into(), json!("adaptive"));
            o
        });
        t.insert(
            "block_binding".into(),
            json!({"prefix_mismatch_behavior": "drop_block"}),
        );
        thinking = Some(t);
    }
    thinking
}

fn lower_tool_config(
    tools: &[ToolDefinition],
    tool_choice: Option<Value>,
    cache: &mut CacheBudget,
) -> Option<Value> {
    if tools.is_empty() {
        None
    } else {
        let mut lowered = vec![];
        for t in tools {
            let mut spec = Object::new();
            spec.insert("name".into(), json!(t.name));
            if !t.description.trim().is_empty() {
                spec.insert("description".into(), json!(t.description));
            }
            spec.insert(
                "inputSchema".into(),
                json!({"json": Value::Object(t.input_schema.clone())}),
            );
            lowered.push(json!({"toolSpec": spec}));
            if let Some(b) = cache.block(t.cache.as_ref()) {
                lowered.push(b);
            }
        }
        let mut o = Object::new();
        o.insert("tools".into(), Value::Array(lowered));
        if let Some(c) = tool_choice {
            o.insert("toolChoice".into(), c);
        }
        Some(Value::Object(o))
    }
}

fn inference_config(g: &GenerationOptions, max_tokens: Option<f64>) -> Option<Value> {
    let stop_empty = g.stop.as_ref().map(|s| s.is_empty()).unwrap_or(true);
    if max_tokens.is_none() && g.temperature.is_none() && g.top_p.is_none() && stop_empty {
        None
    } else {
        let mut o = Object::new();
        if let Some(m) = max_tokens {
            o.insert("maxTokens".into(), num(m));
        }
        if let Some(t) = g.temperature {
            o.insert("temperature".into(), num(t));
        }
        if let Some(t) = g.top_p {
            o.insert("topP".into(), num(t));
        }
        if let Some(s) = &g.stop {
            o.insert("stopSequences".into(), json!(s));
        }
        Some(Value::Object(o))
    }
}

/// Converse's base inferenceConfig has no topK, thinking or effort; models accept them as model-specific
/// fields, so they go through additionalModelRequestFields.
fn additional_fields(
    g: &GenerationOptions,
    thinking: Option<Object>,
    effort: Option<&str>,
    model_id: &str,
) -> Option<Value> {
    {
        let mut o = Object::new();
        if let Some(k) = g.top_k {
            o.insert("top_k".into(), num(k));
        }
        let binding = thinking
            .as_ref()
            .map(|t| t.contains_key("block_binding"))
            .unwrap_or(false);
        if let Some(t) = thinking {
            o.insert("thinking".into(), Value::Object(t));
        }
        if let Some(effort) = effort {
            let (key, value) = effort_fields(model_id, effort);
            o.insert(key.into(), value);
        }
        // Converse takes Anthropic betas in the body, and Bedrock rejects `block_binding` without this one.
        if binding {
            o.insert("anthropic_beta".into(), json!([THINKING_BINDING_BETA]));
        }
        if o.is_empty() {
            None
        } else {
            Some(Value::Object(o))
        }
    }
}

/// Ordered Bedrock Converse body.
pub fn body(request: &LLMRequest) -> Result<Value, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let tool_choice = match &request.tool_choice {
        None => None,
        Some(c) => match match_tool_choice(NAME, c)? {
            ToolChoiceMode::Auto => Some(json!({"auto": {}})),
            ToolChoiceMode::None => None,
            ToolChoiceMode::Required => Some(json!({"any": {}})),
            ToolChoiceMode::Tool(name) => Some(json!({"tool": {"name": name}})),
        },
    };
    let (tools, flattened) = flatten_tool_request(request);
    let g = request.generation_options();
    let options = decode_options(request)?;
    let high_effort = http_body_path(
        request,
        &[
            "additionalModelRequestFields",
            "reasoningConfig",
            "maxReasoningEffort",
        ],
    )
    .and_then(Value::as_str)
        == Some("high");
    let max_tokens = if NOVA2.is_match(&request.model.id)
        && (options.effort.as_deref() == Some("high") || high_effort)
    {
        None
    } else {
        g.max_tokens
    };
    let thinking = resolve_thinking(request, &options, max_tokens);
    let mut cache = CacheBudget::new(&request.model.id, request.compat().cache_format.as_deref());
    let tool_config = lower_tool_config(&tools, tool_choice, &mut cache);
    let system: Vec<Value> = request
        .system
        .iter()
        .filter(|p| !p.text.is_empty())
        .flat_map(|p| cache.text(&p.text, p.cache.as_ref()))
        .collect();
    let messages = lower_messages(&flattened, &mut cache)?;
    if cache.dropped > 0 {
        tracing::warn!(
            "Bedrock Converse: dropped {} cache breakpoint(s); the API allows at most {CAP} per request.",
            cache.dropped
        );
    }
    let inference = inference_config(&g, max_tokens);
    let additional = additional_fields(&g, thinking, options.effort.as_deref(), &request.model.id);
    let guardrail = options.guardrail.map(|g| {
        let mut o = Object::new();
        o.insert("guardrailIdentifier".into(), g["identifier"].clone());
        o.insert("guardrailVersion".into(), g["version"].clone());
        for key in ["trace", "streamProcessingMode"] {
            if let Some(v) = g.get(key) {
                o.insert(key.into(), v.clone());
            }
        }
        Value::Object(o)
    });
    let output_config = options.output_format.map(|f| {
        let mut schema = Object::new();
        schema.insert("schema".into(), json!(crate::json::encode(&f["schema"])));
        for key in ["name", "description"] {
            if let Some(v) = f.get(key) {
                schema.insert(key.into(), v.clone());
            }
        }
        json!({"textFormat": {"type": f["type"], "structure": {"jsonSchema": schema}}})
    });
    let mut f: IndexMap<String, Option<Value>> = IndexMap::new();
    f.insert("modelId".into(), Some(json!(request.model.id)));
    f.insert("messages".into(), Some(Value::Array(messages)));
    f.insert(
        "system".into(),
        if system.is_empty() {
            None
        } else {
            Some(Value::Array(system))
        },
    );
    f.insert("inferenceConfig".into(), inference);
    f.insert("toolConfig".into(), tool_config);
    f.insert("additionalModelRequestFields".into(), additional);
    f.insert(
        "serviceTier".into(),
        options.service_tier.map(|t| json!({"type": t})),
    );
    f.insert("guardrailConfig".into(), guardrail);
    f.insert("outputConfig".into(), output_config);
    f.insert(
        "requestMetadata".into(),
        options.request_metadata.map(Value::Object),
    );
    Ok(Value::Object(
        f.into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    ))
}
