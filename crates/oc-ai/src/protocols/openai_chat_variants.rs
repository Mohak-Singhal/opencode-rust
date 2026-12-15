//! OpenAI Chat wrappers: `zai-chat`, `alibaba-chat`, `venice-chat` (`protocols/{zai,alibaba,venice}-chat.ts`).

use super::openai_chat::{ChatOptions, ChatParser, body_fields, finalize};
use super::shared::fit_thinking_budget;
use super::{Protocol, StreamParser};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::types::*;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::Arc;

fn opt_err(route: &str, key: &str) -> AIError {
    AIError::invalid_request(format!("Invalid {route} provider option `{key}`"))
}

/// A field validator of the ordered-subset picks below.
pub type FieldCheck = fn(&Value) -> bool;

/// Ordered subset of an object (schema struct decode), validating basic types.
fn pick(
    value: &Value,
    keys: &[(&str, FieldCheck)],
    route: &str,
    field: &str,
) -> Result<Value, AIError> {
    let o = value.as_object().ok_or_else(|| opt_err(route, field))?;
    let mut out = Object::new();
    for (k, check) in keys {
        if let Some(v) = o.get(*k) {
            if !check(v) {
                return Err(opt_err(route, field));
            }
            out.insert((*k).into(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

fn is_str(v: &Value) -> bool {
    v.is_string()
}
fn is_bool(v: &Value) -> bool {
    v.is_boolean()
}
fn is_num(v: &Value) -> bool {
    v.is_number()
}
fn is_obj(v: &Value) -> bool {
    v.is_object()
}

fn typed(
    request: &LLMRequest,
    key: &str,
    check: fn(&Value) -> bool,
    route: &str,
) -> Result<Option<Value>, AIError> {
    match request.po(key) {
        None => Ok(None),
        Some(v) if check(v) => Ok(Some(v.clone())),
        Some(_) => Err(opt_err(route, key)),
    }
}

// ---------------------------------------------------------------------------------------------
// zai-chat
// ---------------------------------------------------------------------------------------------

static GLM: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|/)glm-(\d+)(?:\.(\d+))?(?:-|$)").expect("constant regex pattern is valid")
});

fn supports_tool_streaming(model_id: &str) -> bool {
    GLM.captures(model_id)
        .map(|c| {
            let major: u32 = c[1].parse().unwrap_or(0);
            let minor: u32 = c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
            major > 4 || (major == 4 && minor >= 6)
        })
        .unwrap_or(false)
}

pub struct ZaiChat;

impl Protocol for ZaiChat {
    fn id(&self) -> &str {
        "zai-chat"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        const R: &str = "Z.ai Chat";
        typed(request, "reasoningEffort", is_str, R)?;
        let thinking = request
            .po("thinking")
            .map(|v| {
                pick(
                    v,
                    &[("type", is_str), ("clear_thinking", is_bool)],
                    R,
                    "thinking",
                )
            })
            .transpose()?;
        let tool_stream = typed(request, "toolStream", is_bool, R)?;
        let do_sample = typed(request, "doSample", is_bool, R)?;
        let response_format = request
            .po("responseFormat")
            .map(|v| pick(v, &[("type", is_str)], R, "responseFormat"))
            .transpose()?;
        let request_id = typed(request, "requestID", is_str, R)?;
        let user_id = typed(request, "userID", is_str, R)?;
        let mut f = body_fields(request, &ChatOptions::default())?;
        let has_tools = f
            .get("tools")
            .and_then(|t| t.as_ref())
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        f.insert("thinking".into(), thinking);
        let ts = tool_stream.or_else(|| {
            if has_tools && supports_tool_streaming(&request.model.id) {
                Some(json!(true))
            } else {
                None
            }
        });
        f.insert("tool_stream".into(), ts);
        f.insert("do_sample".into(), do_sample);
        f.insert("response_format".into(), response_format);
        f.insert("request_id".into(), request_id);
        f.insert("user_id".into(), user_id);
        Ok(finalize(f))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(ChatParser::new(request))
    }
}

pub fn zai_protocol() -> Arc<dyn Protocol> {
    Arc::new(ZaiChat)
}

pub fn zai_compatibility() -> Compatibility {
    Compatibility {
        max_tokens_field: Some("max_tokens".into()),
        supports_strict_mode: Some(false),
        reasoning_field: Some("reasoning_content".into()),
        zai_tool_stream: Some(false),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------
// alibaba-chat
// ---------------------------------------------------------------------------------------------

pub struct AlibabaChat;

impl Protocol for AlibabaChat {
    fn id(&self) -> &str {
        "alibaba-chat"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        const R: &str = "Alibaba Chat";
        typed(request, "reasoningEffort", is_str, R)?;
        let enable_thinking = typed(request, "enableThinking", is_bool, R)?;
        let budget = typed(
            request,
            "thinkingBudget",
            |v| v.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false),
            R,
        )?;
        let preserve = typed(request, "preserveThinking", is_bool, R)?;
        let clear = typed(request, "clearThinking", is_bool, R)?;
        let thinking = request
            .po("thinking")
            .map(|v| pick(v, &[("type", is_str)], R, "thinking"))
            .transpose()?;
        let tool_stream = typed(request, "toolStream", is_bool, R)?;
        let parallel = typed(request, "parallelToolCalls", is_bool, R)?;
        let repetition = typed(request, "repetitionPenalty", is_num, R)?;
        let response_format = request
            .po("responseFormat")
            .map(|v| {
                pick(
                    v,
                    &[("type", is_str), ("json_schema", is_obj)],
                    R,
                    "responseFormat",
                )
            })
            .transpose()?;
        let enable_search = typed(request, "enableSearch", is_bool, R)?;
        let search_options = request
            .po("searchOptions")
            .map(|v| {
                pick(
                    v,
                    &[
                        ("forced_search", is_bool),
                        ("search_strategy", is_str),
                        ("enable_search_extension", is_bool),
                    ],
                    R,
                    "searchOptions",
                )
            })
            .transpose()?;
        let mut f = body_fields(
            request,
            &ChatOptions {
                cache_control: true,
                assistant: None,
            },
        )?;
        let max_tokens = request.generation.as_ref().and_then(|g| g.max_tokens);
        f.insert("enable_thinking".into(), enable_thinking);
        f.insert(
            "thinking_budget".into(),
            budget
                .and_then(|b| b.as_f64())
                .map(|b| num(fit_thinking_budget(b, max_tokens, 1.0))),
        );
        f.insert("preserve_thinking".into(), preserve);
        f.insert("clear_thinking".into(), clear);
        f.insert("thinking".into(), thinking);
        f.insert("tool_stream".into(), tool_stream);
        let parallel = parallel.or_else(|| {
            request
                .tool_choice
                .as_ref()
                .and_then(|c| c.disable_parallel_tool_use)
                .map(|d| json!(!d))
        });
        f.insert("parallel_tool_calls".into(), parallel);
        f.insert("repetition_penalty".into(), repetition);
        f.insert(
            "top_k".into(),
            request.generation.as_ref().and_then(|g| g.top_k).map(num),
        );
        f.insert("response_format".into(), response_format);
        f.insert("enable_search".into(), enable_search);
        f.insert("search_options".into(), search_options);
        Ok(finalize(f))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(ChatParser::new(request))
    }
}

pub fn alibaba_protocol() -> Arc<dyn Protocol> {
    Arc::new(AlibabaChat)
}

pub fn alibaba_compatibility() -> Compatibility {
    Compatibility {
        max_tokens_field: Some("max_completion_tokens".into()),
        supports_strict_mode: Some(false),
        reasoning_field: Some("reasoning_content".into()),
        zai_tool_stream: Some(false),
        ..Default::default()
    }
}

mod venice;

pub use venice::{VeniceChat, venice_compatibility, venice_protocol};
