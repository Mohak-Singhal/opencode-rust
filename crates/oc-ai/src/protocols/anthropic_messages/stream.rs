//! Streaming response parsing: SSE frame validation, usage and finish-reason mapping, and the [`Parser`].

use super::{ADAPTER, SSE_EVENTS};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::tool_stream::{PendingTool, ToolStream};
use crate::protocols::{Step, StreamParser, decode_json_frame, route_label, shared};
use crate::route::framing::Frame;
use crate::types::{
    CompactionPart, FinishReason, FinishReasonDetails, LLMEvent, LLMRequest, ProviderMetadata,
    ToolResultValue, Usage,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn map_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" | "pause_turn" => FinishReason::Stop,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn u(v: &Value, key: &str) -> Option<u64> {
    crate::json::get_u64(v, key)
}

/// `mapUsage(usage, key, frame?)`: the `message_delta` frame may carry GitHub Copilot's billing.
fn map_usage(usage: Option<&Value>, key: &str, frame: Option<&Value>) -> Option<Usage> {
    let usage = usage.filter(|u| u.is_object())?;
    let iterations: Vec<&Value> = match usage.get("iterations").and_then(Value::as_array) {
        Some(items) if !items.is_empty() => items.iter().collect(),
        _ => vec![usage],
    };
    let last = usage
        .get("iterations")
        .and_then(Value::as_array)
        .and_then(|a| a.last());
    let sum = |field: &str| {
        shared::sum_tokens(&iterations.iter().map(|i| u(i, field)).collect::<Vec<_>>())
    };
    let non_cached = sum("input_tokens");
    let cache_read = sum("cache_read_input_tokens");
    let cache_write = sum("cache_creation_input_tokens");
    let input = shared::sum_tokens(&[non_cached, cache_read, cache_write]);
    let output = sum("output_tokens");
    let reasoning = shared::sum_tokens(
        &iterations
            .iter()
            .map(|i| {
                i.get("output_tokens_details")
                    .and_then(|d| u(d, "thinking_tokens"))
            })
            .collect::<Vec<_>>(),
    );
    let context = last
        .filter(|l| l.get("type").and_then(Value::as_str) == Some("message"))
        .and_then(|l| {
            shared::sum_tokens(&[
                u(l, "input_tokens"),
                u(l, "cache_read_input_tokens"),
                u(l, "cache_creation_input_tokens"),
            ])
        });
    let mut pm = Object::new();
    pm.insert(key.into(), usage.clone());
    Some(Usage {
        context_tokens: context,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: shared::total_tokens(input, output, None),
        cost: shared::reported_billing(usage, frame.as_slice()),
        provider_metadata: Some(pm),
    })
}

fn merge_usage(left: Option<Usage>, right: Option<Usage>, key: &str) -> Option<Usage> {
    let Some(left) = left else { return right };
    let Some(right) = right else {
        return Some(left);
    };
    let non_cached = right
        .non_cached_input_tokens
        .or(left.non_cached_input_tokens);
    let cache_read = right
        .cache_read_input_tokens
        .or(left.cache_read_input_tokens);
    let cache_write = right
        .cache_write_input_tokens
        .or(left.cache_write_input_tokens);
    let input = shared::sum_tokens(&[non_cached, cache_read, cache_write]);
    let output = right.output_tokens.or(left.output_tokens);
    let l = left
        .provider_metadata
        .as_ref()
        .and_then(|p| p.get(key))
        .and_then(Value::as_object);
    let r = right
        .provider_metadata
        .as_ref()
        .and_then(|p| p.get(key))
        .and_then(Value::as_object);
    let merged = crate::json::merge_records(&[l, r]).unwrap_or_default();
    let mut pm = Object::new();
    pm.insert(key.into(), Value::Object(merged));
    Some(Usage {
        context_tokens: right.context_tokens.or(left.context_tokens),
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: right.reasoning_tokens.or(left.reasoning_tokens),
        total_tokens: shared::total_tokens(input, output, None),
        cost: right.cost.or(left.cost),
        provider_metadata: Some(pm),
    })
}

fn pm(key: &str, value: Value) -> ProviderMetadata {
    let mut o = Object::new();
    o.insert(key.into(), value);
    o
}

fn server_tool_name(kind: &str) -> Option<&'static str> {
    match kind {
        "web_search_tool_result" => Some("web_search"),
        "code_execution_tool_result" => Some("code_execution"),
        "web_fetch_tool_result" => Some("web_fetch"),
        _ => None,
    }
}

const STREAM_BLOCK_TYPES: &[&str] = &[
    "compaction",
    "text",
    "thinking",
    "redacted_thinking",
    "tool_use",
    "server_tool_use",
];
const STREAM_DELTA_TYPES: &[&str] = &[
    "compaction_delta",
    "text_delta",
    "thinking_delta",
    "signature_delta",
    "input_json_delta",
];

/// Loose validation of a stream block (`AnthropicStreamBlock`).
fn valid_block(block: &Value) -> bool {
    let Some(o) = block.as_object() else {
        return false;
    };
    if !o.get("type").map(Value::is_string).unwrap_or(false) {
        return false;
    }
    for key in [
        "id",
        "name",
        "text",
        "thinking",
        "signature",
        "data",
        "tool_use_id",
    ] {
        if let Some(v) = o.get(key)
            && !v.is_string()
        {
            return false;
        }
    }
    true
}

fn valid_delta(delta: &Value) -> bool {
    let Some(o) = delta.as_object() else {
        return false;
    };
    for key in ["type", "text", "thinking", "partial_json", "signature"] {
        if let Some(v) = o.get(key)
            && !v.is_string()
        {
            return false;
        }
    }
    for key in ["content", "stop_reason", "stop_sequence"] {
        if let Some(v) = o.get(key)
            && !(v.is_string() || v.is_null())
        {
            return false;
        }
    }
    if let Some(sd) = o.get("stop_details")
        && !(sd.is_null() || sd.is_object())
    {
        return false;
    }
    true
}

pub struct Parser {
    provider: String,
    key: String,
    label: String,
    compactions: BTreeMap<i64, Option<String>>,
    tools: ToolStream,
    signatures: BTreeMap<i64, String>,
    usage: Option<Usage>,
    pending_finish: Option<(FinishReasonDetails, Option<ProviderMetadata>)>,
    lifecycle: Lifecycle,
}

impl Parser {
    pub fn new(request: &LLMRequest) -> Self {
        Self {
            provider: request.model.provider.clone(),
            key: request.metadata_key(),
            label: route_label(request),
            compactions: BTreeMap::new(),
            tools: ToolStream::new(ADAPTER),
            signatures: BTreeMap::new(),
            usage: None,
            pending_finish: None,
            lifecycle: Lifecycle::new(),
        }
    }

    fn invalid_event(&self, event: &Value) -> AIError {
        AIError::invalid_output(ADAPTER, "Invalid anthropic/anthropic-messages stream event")
            .with_body(encode(event))
    }

    fn handle(&mut self, event: &Value) -> Result<Vec<LLMEvent>, AIError> {
        let mut events = vec![];
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        if !SSE_EVENTS.contains(&kind) {
            return Ok(events);
        }
        if kind != "content_block_start"
            && let Some(b) = event.get("content_block")
            && !valid_block(b)
        {
            return Err(self.invalid_event(event));
        }
        if kind != "content_block_delta"
            && let Some(d) = event.get("delta")
            && !valid_delta(d)
        {
            return Err(self.invalid_event(event));
        }
        let index = event.get("index").and_then(Value::as_i64);
        match kind {
            "message_start" => {
                if let Some(usage) = map_usage(
                    event.get("message").and_then(|m| m.get("usage")),
                    &self.key,
                    None,
                ) {
                    self.usage = merge_usage(self.usage.take(), Some(usage), &self.key);
                }
            }
            "content_block_start" => {
                let block = event
                    .get("content_block")
                    .filter(|b| b.is_object())
                    .ok_or_else(|| self.invalid_event(event))?;
                let btype = block
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| self.invalid_event(event))?
                    .to_string();
                if btype == "compaction" {
                    let content = block.get("content");
                    let valid = matches!(content, Some(Value::String(_)) | Some(Value::Null));
                    let Some(index) = index.filter(|_| valid) else {
                        return Err(self.invalid_event(event));
                    };
                    self.compactions
                        .insert(index, content.and_then(Value::as_str).map(String::from));
                    return Ok(events);
                }
                if !STREAM_BLOCK_TYPES.contains(&btype.as_str())
                    && server_tool_name(&btype).is_none()
                {
                    return Ok(events);
                }
                if !valid_block(block) {
                    return Err(self.invalid_event(event));
                }
                let s = |k: &str| block.get(k).and_then(Value::as_str);
                match btype.as_str() {
                    "tool_use" | "server_tool_use" => {
                        let Some(index) = index else {
                            return Err(AIError::invalid_output(
                                ADAPTER,
                                format!("Anthropic {btype} missing index"),
                            ));
                        };
                        let Some(id) = s("id").filter(|i| !i.is_empty()) else {
                            return Err(AIError::invalid_output(
                                ADAPTER,
                                format!("Anthropic tool_use missing id at index {index}"),
                            ));
                        };
                        let input = match block.get("input") {
                            Some(Value::Object(o)) if o.is_empty() => String::new(),
                            Some(v) => encode(v),
                            None => String::new(),
                        };
                        let provider_executed = btype == "server_tool_use";
                        let tool = PendingTool {
                            id: id.into(),
                            name: s("name").unwrap_or("").into(),
                            namespace: None,
                            input,
                            provider_executed,
                            provider_metadata: None,
                        };
                        self.lifecycle.step_start(&mut events);
                        events.push(LLMEvent::ToolInputStart {
                            id: tool.id.clone(),
                            name: tool.name.clone(),
                            namespace: None,
                            provider_executed: if provider_executed { Some(true) } else { None },
                            provider_metadata: None,
                        });
                        self.tools.start(index, tool);
                    }
                    "text" => {
                        if let Some(text) = s("text") {
                            let id = format!("text-{}", index.unwrap_or(0));
                            self.lifecycle.text_start(&mut events, &id, None);
                            if !text.is_empty() {
                                self.lifecycle.text_delta(&mut events, &id, text, None);
                            }
                        }
                    }
                    "thinking" => {
                        if let Some(thinking) = s("thinking") {
                            let id = format!("reasoning-{}", index.unwrap_or(0));
                            let metadata =
                                s("signature").map(|sig| pm(&self.key, json!({"signature": sig})));
                            self.lifecycle
                                .reasoning_start(&mut events, &id, metadata.clone());
                            if !thinking.is_empty() {
                                self.lifecycle.reasoning_delta(
                                    &mut events,
                                    &id,
                                    thinking,
                                    metadata,
                                );
                            }
                            if let (Some(i), Some(sig)) = (index, s("signature")) {
                                self.signatures.insert(i, sig.into());
                            }
                        }
                    }
                    "redacted_thinking" => {
                        if let Some(data) = s("data") {
                            let id = format!("reasoning-{}", index.unwrap_or(0));
                            self.lifecycle.reasoning_start(
                                &mut events,
                                &id,
                                Some(pm(&self.key, json!({"redactedData": data}))),
                            );
                        }
                    }
                    other => {
                        let name = server_tool_name(other).unwrap();
                        let content = block.get("content").cloned().unwrap_or(Value::Null);
                        let is_error = content
                            .as_object()
                            .and_then(|c| c.get("type"))
                            .map(|t| crate::json::js_string(t).ends_with("_tool_result_error"))
                            .unwrap_or(false);
                        self.lifecycle.step_start(&mut events);
                        let mut meta = Object::new();
                        meta.insert("blockType".into(), json!(other));
                        meta.insert("result".into(), content.clone());
                        events.push(LLMEvent::ToolResult {
                            id: s("tool_use_id").unwrap_or("").into(),
                            name: name.into(),
                            namespace: None,
                            result: if is_error {
                                ToolResultValue::Error(content)
                            } else {
                                ToolResultValue::Json(content)
                            },
                            output: None,
                            provider_executed: Some(true),
                            provider_metadata: Some(pm(&self.key, Value::Object(meta))),
                        });
                    }
                }
            }
            "content_block_delta" => {
                let delta = event
                    .get("delta")
                    .filter(|d| d.is_object())
                    .ok_or_else(|| self.invalid_event(event))?;
                if let Some(t) = delta.get("type").and_then(Value::as_str)
                    && !STREAM_DELTA_TYPES.contains(&t)
                {
                    return Ok(events);
                }
                if !valid_delta(delta) {
                    return Err(self.invalid_event(event));
                }
                let dtype = delta.get("type").and_then(Value::as_str).unwrap_or("");
                let s = |k: &str| delta.get(k).and_then(Value::as_str);
                match dtype {
                    "compaction_delta" => {
                        let valid = index
                            .map(|i| self.compactions.contains_key(&i))
                            .unwrap_or(false);
                        let content = delta.get("content");
                        if !valid || content.is_none() {
                            return Err(AIError::invalid_output(
                                ADAPTER,
                                "Compaction delta is missing its block or content",
                            ));
                        }
                        self.compactions.insert(
                            index.unwrap(),
                            content.and_then(Value::as_str).map(String::from),
                        );
                    }
                    "text_delta" => {
                        if let Some(text) = s("text").filter(|t| !t.is_empty()) {
                            let id = format!("text-{}", index.unwrap_or(0));
                            if self.lifecycle.is_text_open(&id) {
                                self.lifecycle.text_delta(&mut events, &id, text, None);
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = s("thinking").filter(|t| !t.is_empty()) {
                            let id = format!("reasoning-{}", index.unwrap_or(0));
                            if self.lifecycle.is_reasoning_open(&id) {
                                self.lifecycle.reasoning_delta(&mut events, &id, text, None);
                            }
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = s("signature").filter(|t| !t.is_empty()) {
                            let i = index.unwrap_or(0);
                            if self.lifecycle.is_reasoning_open(&format!("reasoning-{i}")) {
                                self.signatures.insert(i, sig.into());
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let (Some(i), Some(partial)) =
                            (index, s("partial_json").filter(|p| !p.is_empty()))
                            && self.tools.contains(&i.into())
                        {
                            let mut out = vec![];
                            self.tools.append_existing(
                                i,
                                partial,
                                "Anthropic Messages tool argument delta is missing its tool call",
                                &mut out,
                            )?;
                            if !out.is_empty() {
                                self.lifecycle.step_start(&mut events);
                            }
                            events.extend(out);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let Some(index) = index else {
                    return Ok(events);
                };
                if let Some(content) = self.compactions.remove(&index) {
                    self.lifecycle.step_start(&mut events);
                    events.push(LLMEvent::Compaction(CompactionPart {
                        provider: self.provider.clone(),
                        id: None,
                        encrypted: None,
                        text: Some(content),
                    }));
                    return Ok(events);
                }
                let mut out = vec![];
                self.tools.finish(index, &mut out)?;
                let signature = self.signatures.remove(&index);
                if !out.is_empty() {
                    self.lifecycle.step_start(&mut events);
                } else {
                    self.lifecycle
                        .text_end(&mut events, &format!("text-{index}"), None, None);
                    self.lifecycle.reasoning_end(
                        &mut events,
                        &format!("reasoning-{index}"),
                        signature.map(|s| pm(&self.key, json!({"signature": s}))),
                        None,
                    );
                }
                events.extend(out);
            }
            "message_delta" => {
                let delta = event.get("delta");
                if let Some(d) = delta {
                    if !valid_delta(d) {
                        return Err(self.invalid_event(event));
                    }
                } else {
                    return Err(self.invalid_event(event));
                }
                let usage = map_usage(event.get("usage"), &self.key, Some(event));
                self.usage = merge_usage(self.usage.take(), usage, &self.key);
                let d = delta.unwrap();
                if let Some(stop) = d.get("stop_reason").and_then(Value::as_str) {
                    let metadata = match d.get("stop_sequence").and_then(Value::as_str) {
                        Some(seq) => Some(pm(&self.key, json!({"stopSequence": seq}))),
                        None => self.pending_finish.as_ref().and_then(|p| p.1.clone()),
                    };
                    let details = d.get("stop_details");
                    let category = details
                        .and_then(|x| x.get("category"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let explanation = details
                        .and_then(|x| x.get("explanation"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    self.pending_finish = Some((
                        FinishReasonDetails {
                            normalized: map_finish_reason(stop),
                            raw: Some(stop.into()),
                            category: category.map(String::from),
                            explanation: explanation.map(String::from),
                        },
                        metadata,
                    ));
                }
            }
            "message_stop" => {
                if !self.compactions.is_empty() {
                    return Err(AIError::invalid_output(
                        ADAPTER,
                        "Response ended with an incomplete compaction block",
                    ));
                }
                let mut out = vec![];
                self.tools.finish_all(&mut out)?;
                if !out.is_empty() {
                    self.lifecycle.step_start(&mut events);
                }
                events.extend(out);
                let signatures = std::mem::take(&mut self.signatures);
                for (index, sig) in signatures {
                    self.lifecycle.reasoning_end(
                        &mut events,
                        &format!("reasoning-{index}"),
                        Some(pm(&self.key, json!({"signature": sig}))),
                        None,
                    );
                }
                let (reason, metadata) = self
                    .pending_finish
                    .clone()
                    .unwrap_or((FinishReasonDetails::new(FinishReason::Unknown), None));
                self.lifecycle
                    .finish(&mut events, reason, self.usage.clone(), metadata);
            }
            "error" => {
                let error = event.get("error");
                let t = error
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let m = error
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let message = match (t, m) {
                    (Some(t), Some(m)) => format!("{t}: {m}"),
                    (None, Some(m)) => m.into(),
                    (Some(t), None) => t.into(),
                    _ => "Anthropic Messages stream error".into(),
                };
                return Err(classify_provider_failure(
                    ProviderFailure::new(message).raw_body(encode(event)),
                ));
            }
            _ => {}
        }
        Ok(events)
    }
}

impl StreamParser for Parser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        let event = shared::with_untyped_frame(decode_json_frame(ADAPTER, &self.label, frame)?);
        if !event.is_object() || !event.get("type").map(Value::is_string).unwrap_or(false) {
            return Err(AIError::invalid_output(
                ADAPTER,
                format!("Invalid {} stream event", self.label),
            ));
        }
        Ok(Step::events(self.handle(&event)?))
    }
}
