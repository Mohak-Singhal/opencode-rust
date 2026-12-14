//! Gemini stream parsing: finish-reason and usage mapping and the [`GeminiParser`].

use super::{ADAPTER, content_filtered};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::media::MediaAsset;
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::{Step, StreamParser, decode_json_frame, route_label, shared};
use crate::route::framing::Frame;
use crate::types::{
    FinishReason, FinishReasonDetails, LLMEvent, LLMRequest, ProviderMetadata, Usage,
};
use serde_json::{Value, json};
use std::collections::HashSet;

fn map_finish(reason: Option<&str>, has_tool_calls: bool) -> Option<FinishReason> {
    Some(match reason {
        None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Unknown
            }
        }
        Some("STOP") => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("MAX_TOKENS") => FinishReason::Length,
        Some(r) if content_filtered(r) => FinishReason::ContentFilter,
        Some(
            "MALFORMED_FUNCTION_CALL"
            | "UNEXPECTED_TOOL_CALL"
            | "NO_IMAGE"
            | "TOO_MANY_TOOL_CALLS"
            | "MISSING_THOUGHT_SIGNATURE"
            | "MALFORMED_RESPONSE",
        ) => return None,
        Some(_) => FinishReason::Unknown,
    })
}

fn map_usage(usage: &Value, key: &str) -> Option<Usage> {
    map_usage_with(usage, key, usage)
}

/// `mapUsage(usage, key, metadata)`: the token counts of `usage`, with `metadata` as provider metadata.
fn map_usage_with(usage: &Value, key: &str, metadata: &Value) -> Option<Usage> {
    if !usage.is_object() {
        return None;
    }
    let u = |k: &str| crate::json::get_u64(usage, k);
    // `toolUsePromptTokenCount` is additional billed input.
    let prompt = shared::sum_tokens(&[u("promptTokenCount"), u("toolUsePromptTokenCount")]);
    let cached = u("cachedContentTokenCount");
    let thoughts = u("thoughtsTokenCount");
    let visible = u("candidatesTokenCount");
    let output = visible.map(|v| v + thoughts.unwrap_or(0));
    let mut pm = Object::new();
    pm.insert(key.into(), metadata.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: prompt,
        output_tokens: output,
        non_cached_input_tokens: shared::subtract_tokens(prompt, cached),
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: thoughts,
        total_tokens: shared::total_tokens(prompt, output, u("totalTokenCount")),
        cost: shared::reported_cost(usage),
        provider_metadata: Some(pm),
    })
}

/// `mapContinuedUsage`: continued requests retain the first request's input instead of summing re-billed
/// prompts. Complete billed counts, including tool-use prompts from later requests, remain in provider metadata.
fn map_continued_usage(requests: &[Value], key: &str) -> Option<Usage> {
    let sum = |field: &str| {
        shared::sum_tokens(
            &requests
                .iter()
                .map(|u| crate::json::get_u64(u, field))
                .collect::<Vec<_>>(),
        )
    };
    let first = |field: &str| {
        requests
            .first()
            .and_then(|u| crate::json::get_u64(u, field))
    };
    let object = |fields: &[(&str, Option<u64>)]| {
        let mut o = Object::new();
        for (k, v) in fields {
            if let Some(v) = v {
                o.insert((*k).into(), json!(v));
            }
        }
        o
    };
    let mut usage = object(&[
        ("promptTokenCount", first("promptTokenCount")),
        ("toolUsePromptTokenCount", first("toolUsePromptTokenCount")),
        ("cachedContentTokenCount", first("cachedContentTokenCount")),
        ("candidatesTokenCount", sum("candidatesTokenCount")),
        ("thoughtsTokenCount", sum("thoughtsTokenCount")),
    ]);
    // Every continued request is billed on its own.
    if let Some(cost) = shared::sum_costs(
        &requests
            .iter()
            .map(shared::reported_cost)
            .collect::<Vec<_>>(),
    ) {
        usage.insert("cost".into(), json!(cost));
    }
    let mut metadata = object(&[
        ("promptTokenCount", sum("promptTokenCount")),
        ("toolUsePromptTokenCount", sum("toolUsePromptTokenCount")),
        ("cachedContentTokenCount", sum("cachedContentTokenCount")),
        ("candidatesTokenCount", sum("candidatesTokenCount")),
        ("thoughtsTokenCount", sum("thoughtsTokenCount")),
        ("totalTokenCount", sum("totalTokenCount")),
    ]);
    metadata.insert("requests".into(), json!(requests.len()));
    map_usage_with(&Value::Object(usage), key, &Value::Object(metadata))
}

const RECOVERABLE_FINISH_REASONS: &[&str] = &[
    "MALFORMED_RESPONSE",
    "MALFORMED_FUNCTION_CALL",
    "UNEXPECTED_TOOL_CALL",
];

pub struct GeminiParser {
    route: String,
    key: String,
    has_tool_calls: bool,
    lifecycle: Lifecycle,
    next_reasoning: u32,
    next_text: u32,
    reasoning_id: Option<String>,
    text_id: Option<String>,
    reasoning_sig: Option<String>,
    text_sig: Option<String>,
    seen_call_ids: HashSet<String>,
    finish_reason: Option<String>,
    /// The latest `usageMetadata` of the current request (cumulative within one request).
    usage: Option<Value>,
    /// Usage of the earlier requests of a response Gemini continued across requests.
    continued_usage: Option<Vec<Value>>,
    prompt_feedback: Option<Value>,
}

impl GeminiParser {
    pub fn new(request: &LLMRequest) -> Self {
        Self {
            route: route_label(request),
            key: request.metadata_key(),
            has_tool_calls: false,
            lifecycle: Lifecycle::new(),
            next_reasoning: 0,
            next_text: 0,
            reasoning_id: None,
            text_id: None,
            reasoning_sig: None,
            text_sig: None,
            seen_call_ids: HashSet::new(),
            finish_reason: None,
            usage: None,
            continued_usage: None,
            prompt_feedback: None,
        }
    }

    fn sig_meta(&self, sig: &Option<String>) -> Option<ProviderMetadata> {
        sig.as_ref().map(|s| {
            let mut o = Object::new();
            o.insert(self.key.clone(), json!({"thoughtSignature": s}));
            o
        })
    }

    fn close_reasoning(&mut self, events: &mut Vec<LLMEvent>) {
        if let Some(id) = self.reasoning_id.take() {
            let meta = self.sig_meta(&self.reasoning_sig);
            self.lifecycle.reasoning_end(events, &id, meta, None);
            self.reasoning_sig = None;
        }
    }

    fn close_text(&mut self, events: &mut Vec<LLMEvent>) {
        if let Some(id) = self.text_id.take() {
            let meta = self.sig_meta(&self.text_sig);
            self.lifecycle.text_end(events, &id, meta, None);
            self.text_sig = None;
        }
    }

    fn handle(&mut self, event: &Value) -> Result<Vec<LLMEvent>, AIError> {
        if let Some(error) = event.get("error") {
            if let Some(e) = error.as_object() {
                let message = e
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        e.get("status")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("Gemini provider error");
                let status = e
                    .get("code")
                    .and_then(Value::as_f64)
                    .filter(|c| c.fract() == 0.0 && (0.0..=65535.0).contains(c))
                    .map(|c| c as u16);
                return Err(classify_provider_failure(ProviderFailure {
                    message: message.into(),
                    status,
                    raw_body: Some(encode(event)),
                    ..Default::default()
                }));
            }
            return Err(AIError::invalid_output(
                &self.route,
                format!("Invalid {} stream event", self.route),
            )
            .with_body(encode(event)));
        }
        if let Some(pf) = event.get("promptFeedback").filter(|v| !v.is_null()) {
            self.prompt_feedback = Some(pf.clone());
        }
        if let Some(usage) = event.get("usageMetadata").filter(|v| v.is_object()) {
            self.usage = Some(usage.clone());
        }
        let candidate = event
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|c| c.first());
        // `terminalFinishReason`: `FINISH_REASON_UNSPECIFIED` does not end the request.
        let finish = candidate
            .and_then(|c| c.get("finishReason"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "FINISH_REASON_UNSPECIFIED")
            .map(String::from);
        if let Some(f) = &finish
            && map_finish(Some(f), self.has_tool_calls).is_none()
        {
            // Gemini sporadically ends a valid request with a malformed response or call; continuing or
            // resending it recovers, so those are retryable incomplete streams.
            let message = format!("Gemini stopped with {f}");
            let error = if RECOVERABLE_FINISH_REASONS.contains(&f.as_str()) {
                AIError::incomplete_stream(&self.route, message)
            } else {
                AIError::invalid_output(&self.route, message)
            };
            return Err(error.with_body(encode(event)));
        }
        let mut events = vec![];
        let content = candidate
            .and_then(|c| c.get("content"))
            .filter(|c| c.is_object());
        if let Some(content) = content {
            for part in content
                .get("parts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let Some(obj) = part.as_object() else {
                    return Err(AIError::invalid_output(
                        ADAPTER,
                        format!("Invalid {} stream event", self.route),
                    )
                    .with_body(encode(event)));
                };
                if !["text", "inlineData", "functionCall", "functionResponse"]
                    .iter()
                    .any(|k| obj.contains_key(*k))
                {
                    continue;
                }
                let sig = obj
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let thought = obj.get("thought").and_then(Value::as_bool).unwrap_or(false);
                let is_text = obj.get("text").map(Value::is_string).unwrap_or(false);
                if let Some(s) = &sig {
                    if thought && is_text {
                        self.reasoning_sig = Some(s.clone());
                    } else if is_text {
                        self.text_sig = Some(s.clone());
                    }
                }
                if let Some(inline) = obj.get("inlineData").filter(|_| !is_text) {
                    let (Some(mime), Some(data)) = (
                        inline.get("mimeType").and_then(Value::as_str),
                        inline.get("data").and_then(Value::as_str),
                    ) else {
                        return Err(AIError::invalid_output(
                            ADAPTER,
                            format!("Invalid {} stream event", self.route),
                        )
                        .with_body(encode(event)));
                    };
                    self.lifecycle.step_start(&mut events);
                    let meta = self.sig_meta(&sig);
                    events.push(LLMEvent::Media {
                        media: MediaAsset::base64(data, mime),
                        provider_metadata: meta,
                    });
                    continue;
                }
                if is_text {
                    let text = obj["text"].as_str().unwrap();
                    if text.is_empty() {
                        continue;
                    }
                    if thought {
                        self.close_text(&mut events);
                        if self.reasoning_id.is_none() {
                            self.reasoning_id = Some(format!("reasoning-{}", self.next_reasoning));
                            self.next_reasoning += 1;
                        }
                        let id = self.reasoning_id.clone().unwrap();
                        let meta = self.sig_meta(&sig);
                        self.lifecycle.reasoning_delta(&mut events, &id, text, meta);
                        continue;
                    }
                    self.close_reasoning(&mut events);
                    if self.text_id.is_none() {
                        self.text_id = Some(format!("text-{}", self.next_text));
                        self.next_text += 1;
                    }
                    let id = self.text_id.clone().unwrap();
                    let meta = self.sig_meta(&self.text_sig);
                    self.lifecycle.text_delta(&mut events, &id, text, meta);
                    self.text_sig = None;
                    continue;
                }
                if let Some(call) = obj.get("functionCall") {
                    let Some(name) = call.get("name").and_then(Value::as_str) else {
                        return Err(AIError::invalid_output(
                            ADAPTER,
                            format!("Invalid {} stream event", self.route),
                        )
                        .with_body(encode(event)));
                    };
                    let input = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    let supplied = call.get("id").and_then(Value::as_str).map(String::from);
                    let duplicate = supplied
                        .as_ref()
                        .map(|s| self.seen_call_ids.contains(s))
                        .unwrap_or(false);
                    if let Some(s) = &supplied {
                        self.seen_call_ids.insert(s.clone());
                    }
                    let id = match supplied {
                        Some(s) if !duplicate => s,
                        _ => format!("tool_{}", uuid::Uuid::new_v4().simple()),
                    };
                    self.close_reasoning(&mut events);
                    self.close_text(&mut events);
                    self.lifecycle.step_start(&mut events);
                    let meta = self.sig_meta(&sig);
                    events.push(LLMEvent::ToolCall {
                        id,
                        name: name.into(),
                        namespace: None,
                        input,
                        provider_executed: None,
                        provider_metadata: meta,
                    });
                    self.has_tool_calls = true;
                }
            }
        }
        if finish.is_some() {
            self.finish_reason = finish;
        }
        Ok(events)
    }

    fn finish(&mut self) -> Vec<LLMEvent> {
        let block = if self.finish_reason.is_none() {
            self.prompt_feedback
                .as_ref()
                .and_then(|p| p.get("blockReason"))
                .and_then(Value::as_str)
                .map(String::from)
        } else {
            None
        };
        let reason = self.finish_reason.clone().or_else(|| block.clone());
        if reason.is_none() && self.usage.is_none() && self.continued_usage.is_none() {
            return vec![];
        }
        let mut events = vec![];
        self.close_reasoning(&mut events);
        self.close_text(&mut events);
        let normalized = if block.is_some() {
            FinishReason::ContentFilter
        } else {
            map_finish(reason.as_deref(), self.has_tool_calls).unwrap_or(FinishReason::Unknown)
        };
        let metadata = self.prompt_feedback.as_ref().map(|pf| {
            let mut o = Object::new();
            o.insert(self.key.clone(), json!({"promptFeedback": pf}));
            o
        });
        let usage = match &self.continued_usage {
            None => self.usage.as_ref().and_then(|u| map_usage(u, &self.key)),
            Some(continued) => {
                let mut requests = continued.clone();
                requests.push(self.usage.clone().unwrap_or_else(|| json!({})));
                map_continued_usage(&requests, &self.key)
            }
        };
        self.lifecycle.finish(
            &mut events,
            FinishReasonDetails::raw(normalized, reason),
            usage,
            metadata,
        );
        events
    }
}

impl StreamParser for GeminiParser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        let event = decode_json_frame(ADAPTER, &self.route, frame)?;
        Ok(Step::events(self.handle(&event)?))
    }
    fn on_halt(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        Ok(self.finish())
    }
    /// Usage is cumulative within one request, so the next request of the same response counts from zero.
    fn next_request(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        self.finish_reason = None;
        self.prompt_feedback = None;
        let usage = self.usage.take().unwrap_or_else(|| json!({}));
        self.continued_usage
            .get_or_insert_with(Vec::new)
            .push(usage);
        Ok(vec![])
    }
}
