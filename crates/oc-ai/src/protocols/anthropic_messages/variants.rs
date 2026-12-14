//! The [`Protocol`] implementations: Anthropic itself and the Alibaba, Z.ai, Meta and Vertex variants.

use super::body::{beta_prepare_headers, body_fields};
use super::lower::supports_effort_updates;
use super::stream::Parser;
use super::{ADAPTER, DEFAULT_BASE_URL, PATH, finalize, framing, invalid, options_error};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared::{fit_thinking_budget, flatten_tool_request};
use crate::protocols::{Protocol, StreamParser};
use crate::route::{Endpoint, Headers, Route};
use crate::types::LLMRequest;
use serde_json::{Value, json};
use std::sync::Arc;

pub struct AnthropicMessages;

impl Protocol for AnthropicMessages {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        Ok(finalize(body_fields(request)?))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
    fn supports_effort_updates(&self, request: &LLMRequest) -> bool {
        supports_effort_updates(request)
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(AnthropicMessages)
}

/// Canonical `anthropic-messages` route (auth configured by provider factories).
pub fn route() -> Route {
    let endpoint = Endpoint::dynamic(Some(DEFAULT_BASE_URL), |request, _| {
        if request.model.provider == "anthropic" {
            format!("{PATH}?beta=true")
        } else {
            PATH.to_string()
        }
    });
    beta_prepare_headers(
        Route::new(ADAPTER, protocol(), endpoint, framing())
            .initial_provider("anthropic", Some("anthropic"))
            .headers_fn(|_| {
                let mut h = Headers::new();
                h.insert("anthropic-version".into(), "2023-06-01".into());
                h
            }),
    )
}

fn without_po_key(request: &LLMRequest, key: &str) -> LLMRequest {
    let mut r = request.clone();
    if let Some(po) = r.provider_options.as_mut() {
        po.shift_remove(key);
    }
    r
}

/// `alibaba-messages`.
pub struct AlibabaMessages;

impl Protocol for AlibabaMessages {
    fn id(&self) -> &str {
        "alibaba-messages"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let thinking = match request.po("thinking") {
            None => None,
            Some(v) => {
                let o = v.as_object().ok_or_else(|| options_error("thinking"))?;
                let kind = o
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| options_error("thinking"))?
                    .to_string();
                let budget = o
                    .get("budgetTokens")
                    .filter(|v| !v.is_null())
                    .or_else(|| o.get("budget_tokens").filter(|v| !v.is_null()));
                let budget = match budget {
                    None => None,
                    Some(b) => {
                        let f = b
                            .as_f64()
                            .filter(|f| f.fract() == 0.0)
                            .ok_or_else(|| options_error("thinking"))?;
                        Some(f)
                    }
                };
                Some((kind, budget))
            }
        };
        if let Some(e) = request.po("effort")
            && !e.is_string()
        {
            return Err(options_error("effort"));
        }
        let mut fields = body_fields(&without_po_key(request, "thinking"))?;
        let max_tokens = fields
            .get("max_tokens")
            .and_then(|v| v.as_ref())
            .and_then(Value::as_f64);
        let thinking = thinking.map(|(kind, budget)| {
            let mut o = Object::new();
            o.insert("type".into(), json!(kind));
            if let Some(b) = budget {
                o.insert(
                    "budget_tokens".into(),
                    num(fit_thinking_budget(b, max_tokens, 1.0)),
                );
            }
            Value::Object(o)
        });
        fields.insert("thinking".into(), thinking);
        Ok(finalize(fields))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
}

pub fn alibaba_protocol() -> Arc<dyn Protocol> {
    Arc::new(AlibabaMessages)
}

/// `zai-messages`: thinking replaced by PO.thinking `{type}`.
pub struct ZaiMessages;

impl Protocol for ZaiMessages {
    fn id(&self) -> &str {
        "zai-messages"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let thinking = match request.po("thinking") {
            None => None,
            Some(v) => {
                let kind = v
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| options_error("thinking"))?;
                Some(json!({ "type": kind }))
            }
        };
        let mut fields = body_fields(&without_po_key(request, "thinking"))?;
        fields.insert("thinking".into(), thinking);
        Ok(finalize(fields))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
}

pub fn zai_protocol() -> Arc<dyn Protocol> {
    Arc::new(ZaiMessages)
}

/// `meta-messages`: native `meta` web search tools.
pub struct MetaMessages;

impl Protocol for MetaMessages {
    fn id(&self) -> &str {
        "meta-messages"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let (flat, projected) = flatten_tool_request(request);
        let mut fields = body_fields(&projected)?;
        // Meta cannot see video nested in tool results: it moves to the end of that user message.
        if let Some(Some(Value::Array(messages))) = fields.get_mut("messages") {
            for message in messages.iter_mut() {
                if message.get("role").and_then(Value::as_str) != Some("user") {
                    continue;
                }
                let Some(Value::Array(content)) = message.get_mut("content") else {
                    continue;
                };
                let mut videos = vec![];
                for block in content.iter_mut() {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(Value::Array(items)) = block.get_mut("content") else {
                        continue;
                    };
                    let (moved, kept): (Vec<Value>, Vec<Value>) =
                        items.drain(..).partition(|item| {
                            item.get("type").and_then(Value::as_str) == Some("video")
                        });
                    *items = kept;
                    videos.extend(moved);
                }
                content.extend(videos);
            }
        }
        if let Some(Some(Value::Array(tools))) = fields.get_mut("tools") {
            for (index, tool) in tools.iter_mut().enumerate() {
                let Some(native) = flat.get(index).and_then(|t| t.native.as_ref()) else {
                    continue;
                };
                let search = native
                    .get("meta")
                    .and_then(Value::as_object)
                    .ok_or_else(|| invalid("Invalid Meta web search tool"))?;
                if search.get("type").and_then(Value::as_str) != Some("web_search") {
                    return Err(invalid("Invalid Meta web search tool"));
                }
                if search
                    .get("search_context_size")
                    .map(|v| !v.is_null())
                    .unwrap_or(false)
                {
                    return Err(invalid("Meta Messages does not support searchContextSize"));
                }
                let mut o = Object::new();
                o.insert("type".into(), json!("web_search"));
                o.insert("name".into(), json!("web_search"));
                if let Some(loc) = search.get("user_location") {
                    o.insert("user_location".into(), loc.clone());
                }
                *tool = Value::Object(o);
            }
        }
        Ok(finalize(fields))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
    fn supports_effort_updates(&self, _request: &LLMRequest) -> bool {
        false
    }
}

pub fn meta_protocol() -> Arc<dyn Protocol> {
    Arc::new(MetaMessages)
}

/// Google Vertex Messages body: drop `model`, append `anthropic_version`.
pub struct VertexMessages;

pub const VERTEX_ANTHROPIC_VERSION: &str = "vertex-2023-10-16";

impl Protocol for VertexMessages {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let mut fields = body_fields(request)?;
        fields.shift_remove("model");
        fields.insert(
            "anthropic_version".into(),
            Some(json!(VERTEX_ANTHROPIC_VERSION)),
        );
        Ok(finalize(fields))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
    fn supports_effort_updates(&self, request: &LLMRequest) -> bool {
        supports_effort_updates(request)
    }
}

pub fn vertex_protocol() -> Arc<dyn Protocol> {
    Arc::new(VertexMessages)
}

// ---------------------------------------------------------------------------------------------
// Stream parsing
// ---------------------------------------------------------------------------------------------
