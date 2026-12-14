//! Converse stream parsing: finish-reason and usage mapping and the [`Parser`].

use super::ADAPTER;
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::tool_stream::{PendingTool, ToolStream};
use crate::protocols::{Step, StreamParser, route_label, shared};
use crate::route::framing::Frame;
use crate::types::{
    FinishReason, FinishReasonDetails, LLMEvent, LLMRequest, ProviderMetadata, Usage,
};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn map_finish(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" => FinishReason::Stop,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "content_filtered" | "guardrail_intervened" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn map_usage(usage: &Value, key: &str) -> Option<Usage> {
    if !usage.is_object() {
        return None;
    }
    let u = |k: &str| crate::json::get_u64(usage, k);
    let input = shared::sum_tokens(&[
        u("inputTokens"),
        u("cacheReadInputTokens"),
        u("cacheWriteInputTokens"),
    ]);
    // Provider metadata is the decoded `BedrockUsageSchema`: its five counts only (`serverToolUsage` and other
    // members are dropped).
    let mut decoded = Object::new();
    for k in [
        "inputTokens",
        "outputTokens",
        "totalTokens",
        "cacheReadInputTokens",
        "cacheWriteInputTokens",
    ] {
        if let Some(v) = usage.get(k).filter(|v| v.is_number()) {
            decoded.insert(k.into(), v.clone());
        }
    }
    let mut pm = Object::new();
    pm.insert(key.into(), Value::Object(decoded));
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: u("outputTokens"),
        non_cached_input_tokens: u("inputTokens"),
        cache_read_input_tokens: u("cacheReadInputTokens"),
        cache_write_input_tokens: u("cacheWriteInputTokens"),
        reasoning_tokens: None,
        total_tokens: shared::total_tokens(input, u("outputTokens"), u("totalTokens")),
        cost: None,
        provider_metadata: Some(pm),
    })
}

pub struct Parser {
    key: String,
    label: String,
    tools: ToolStream,
    finish: Option<FinishReasonDetails>,
    usage: Option<Usage>,
    has_tool_calls: bool,
    lifecycle: Lifecycle,
    signatures: BTreeMap<i64, String>,
    redacted: BTreeMap<i64, Vec<u8>>,
}

impl Parser {
    pub fn new(request: &LLMRequest) -> Self {
        Self {
            key: request.metadata_key(),
            label: route_label(request),
            tools: ToolStream::new(ADAPTER),
            finish: None,
            usage: None,
            has_tool_calls: false,
            lifecycle: Lifecycle::new(),
            signatures: BTreeMap::new(),
            redacted: BTreeMap::new(),
        }
    }

    fn pm(&self, value: Value) -> ProviderMetadata {
        let mut o = Object::new();
        o.insert(self.key.clone(), value);
        o
    }

    fn handle(&mut self, event: &Value) -> Result<Vec<LLMEvent>, AIError> {
        let mut events = vec![];
        let raw = |e: &Value| {
            e.get("rawBody")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| encode(e))
        };
        if let Some(start) = event.get("contentBlockStart")
            && let Some(tool) = start.get("start").and_then(|s| s.get("toolUse"))
        {
            let index = start
                .get("contentBlockIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let id = tool
                .get("toolUseId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            self.lifecycle.step_start(&mut events);
            events.push(LLMEvent::ToolInputStart {
                id: id.clone(),
                name: name.clone(),
                namespace: None,
                provider_executed: None,
                provider_metadata: None,
            });
            self.tools.start(index, PendingTool::new(id, name));
            return Ok(events);
        }
        if let Some(delta_event) = event.get("contentBlockDelta") {
            let index = delta_event
                .get("contentBlockIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let delta = delta_event.get("delta");
            if let Some(text) = delta
                .and_then(|d| d.get("text"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                self.lifecycle
                    .text_delta(&mut events, &format!("text-{index}"), text, None);
                return Ok(events);
            }
            if let Some(reasoning) = delta
                .and_then(|d| d.get("reasoningContent"))
                .filter(|r| r.is_object())
            {
                let chunk = match reasoning.get("redactedContent").and_then(Value::as_str) {
                    None => None,
                    Some(b) => Some(base64::engine::general_purpose::STANDARD.decode(b).map_err(|_| {
                        AIError::invalid_output(ADAPTER, "Bedrock Converse reasoningContent.redactedContent contains invalid base64 data")
                    })?),
                };
                let signature = reasoning
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let data = reasoning.get("data").and_then(Value::as_str);
                let metadata = if let Some(sig) = signature {
                    Some(self.pm(json!({"signature": sig})))
                } else if chunk.is_none()
                    && let Some(data) = data
                {
                    Some(self.pm(json!({"redactedData": data})))
                } else {
                    None
                };
                let id = format!("reasoning-{index}");
                let text = reasoning.get("text").and_then(Value::as_str);
                if text.is_some() || metadata.is_some() {
                    self.lifecycle
                        .reasoning_delta(&mut events, &id, text.unwrap_or(""), metadata);
                } else if chunk.is_some() {
                    self.lifecycle.reasoning_start(&mut events, &id, None);
                }
                match chunk {
                    Some(c) => self.redacted.entry(index).or_default().extend(c),
                    None => {
                        if data.is_some() {
                            self.redacted.remove(&index);
                        }
                    }
                }
                if let Some(sig) = signature {
                    self.signatures.insert(index, sig.into());
                }
                return Ok(events);
            }
            if let Some(input) = delta
                .and_then(|d| d.get("toolUse"))
                .and_then(|t| t.get("input"))
                .and_then(Value::as_str)
            {
                let mut out = vec![];
                if self.tools.append(index, input, &mut out).is_some() && !out.is_empty() {
                    self.lifecycle.step_start(&mut events);
                }
                events.extend(out);
                return Ok(events);
            }
            return Ok(events);
        }
        if let Some(stop) = event.get("contentBlockStop") {
            let index = stop
                .get("contentBlockIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let mut out = vec![];
            self.tools.finish(index, &mut out)?;
            if !out.is_empty() {
                self.lifecycle.step_start(&mut events);
            } else {
                let metadata = if let Some(sig) = self.signatures.get(&index) {
                    Some(self.pm(json!({"signature": sig})))
                } else {
                    self.redacted.get(&index).map(|chunks| self.pm(json!({"redactedData": base64::engine::general_purpose::STANDARD.encode(chunks)})))
                };
                self.lifecycle
                    .text_end(&mut events, &format!("text-{index}"), None, None);
                self.lifecycle.reasoning_end(
                    &mut events,
                    &format!("reasoning-{index}"),
                    metadata,
                    None,
                );
            }
            if out.iter().any(|e| {
                matches!(
                    e,
                    LLMEvent::ToolCall { .. } | LLMEvent::ToolInputError { .. }
                )
            }) {
                self.has_tool_calls = true;
            }
            events.extend(out);
            self.signatures.remove(&index);
            self.redacted.remove(&index);
            return Ok(events);
        }
        if let Some(stop) = event.get("messageStop") {
            let reason = stop.get("stopReason").and_then(Value::as_str).unwrap_or("");
            if reason == "malformed_model_output" || reason == "malformed_tool_use" {
                return Err(AIError::invalid_output(
                    ADAPTER,
                    format!("Bedrock Converse stopped with {reason}"),
                )
                .with_body(raw(event)));
            }
            self.finish = Some(FinishReasonDetails::raw(
                map_finish(reason),
                Some(reason.into()),
            ));
            return Ok(events);
        }
        if let Some(metadata) = event.get("metadata") {
            if let Some(u) = metadata.get("usage").and_then(|u| map_usage(u, &self.key)) {
                self.usage = Some(u);
            }
            return Ok(events);
        }
        if let Some(exception) = event.get("exception") {
            let details = exception.get("details");
            let message = details
                .and_then(|d| d.get("message"))
                .and_then(Value::as_str)
                .or_else(|| {
                    details
                        .and_then(|d| d.get("originalMessage"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("Bedrock Converse stream error");
            let mut clean = event.clone();
            if let Some(o) = clean.as_object_mut() {
                o.shift_remove("rawBody");
            }
            // The original HTTP status lets throttling and server errors classify like HTTP failures.
            let status = details
                .and_then(|d| d.get("originalStatusCode"))
                .and_then(Value::as_f64)
                .filter(|s| s.fract() == 0.0 && (0.0..=f64::from(u16::MAX)).contains(s))
                .map(|s| s as u16);
            return Err(classify_provider_failure(
                ProviderFailure::new(message)
                    .status(status)
                    .raw_body(encode(&clean)),
            )
            .with_body(raw(event)));
        }
        Ok(events)
    }
}

impl StreamParser for Parser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        let event = match frame {
            Frame::Json(v) => v.clone(),
            Frame::Text(t) => serde_json::from_str(t).map_err(|_| {
                AIError::invalid_output(ADAPTER, format!("Invalid {} stream event", self.label))
                    .with_body(t.clone())
            })?,
        };
        Ok(Step::events(self.handle(&event)?))
    }

    fn on_halt(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        let Some(finish) = self.finish.clone() else {
            return Ok(vec![]);
        };
        let mut events = vec![];
        let mut reason = finish;
        if reason.normalized == FinishReason::Stop && self.has_tool_calls {
            reason.normalized = FinishReason::ToolCalls;
        }
        let redacted = std::mem::take(&mut self.redacted);
        for (index, chunks) in redacted {
            let meta = match self.signatures.get(&index) {
                Some(sig) => self.pm(json!({"signature": sig})),
                None => self.pm(json!({"redactedData": base64::engine::general_purpose::STANDARD.encode(chunks)})),
            };
            self.lifecycle.reasoning_end(
                &mut events,
                &format!("reasoning-{index}"),
                Some(meta),
                None,
            );
        }
        self.lifecycle
            .finish(&mut events, reason, self.usage.clone(), None);
        Ok(events)
    }
}
