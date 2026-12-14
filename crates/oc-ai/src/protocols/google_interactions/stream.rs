//! Interactions stream parsing: usage mapping, the event parser and failure classification.

use super::{ADAPTER, CONTINUATION};
use crate::error::{AIError, ProviderFailure, classify_provider_failure, provider_error_message};
use crate::json::{Object, encode};
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::tool_stream::{PendingTool, StreamKey, ToolStream};
use crate::protocols::{Step, StreamParser, decode_json_frame, shared};
use crate::route::framing::Frame;
use crate::types::{FinishReason, FinishReasonDetails, LLMEvent, ProviderMetadata, Usage};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `mapUsage(usage, key, continued)`: a response continued across requests bills its input once per request, so the
/// logical call keeps the first request's input and sums the output; the per-request totals stay in provider metadata.
fn map_usage(usage: Option<&Value>, key: &str, continued: &[Option<Value>]) -> Option<Usage> {
    if usage.is_none() && continued.iter().all(Option::is_none) {
        return None;
    }
    let first = if continued.is_empty() {
        usage
    } else {
        continued[0].as_ref()
    };
    let hops: Vec<Option<&Value>> = continued
        .iter()
        .map(Option::as_ref)
        .chain(std::iter::once(usage))
        .collect();
    let field = |hop: Option<&Value>, k: &str| hop.and_then(|h| crate::json::get_u64(h, k));
    let sum =
        |k: &str| shared::sum_tokens(&hops.iter().map(|hop| field(*hop, k)).collect::<Vec<_>>());
    let input = field(first, "total_input_tokens");
    let cached = field(first, "total_cached_tokens");
    let reasoning = sum("total_thought_tokens");
    let text = sum("total_output_tokens");
    let output = if continued.is_empty() {
        text.map(|t| t + reasoning.unwrap_or(0))
    } else {
        shared::sum_tokens(&[text, reasoning])
    };
    let metadata = if continued.is_empty() {
        usage.cloned().unwrap_or_else(|| json!({}))
    } else {
        // Keep re-billed input in provider metadata, separate from the logical call's input.
        let mut o = Object::new();
        let mut put = |k: &str, v: Option<u64>| {
            if let Some(v) = v {
                o.insert(k.into(), json!(v));
            }
        };
        put("total_input_tokens", sum("total_input_tokens"));
        put("total_cached_tokens", sum("total_cached_tokens"));
        put("total_output_tokens", text);
        put("total_thought_tokens", reasoning);
        put("total_tokens", sum("total_tokens"));
        o.insert("requests".into(), json!(hops.len()));
        Value::Object(o)
    };
    let mut pm = Object::new();
    pm.insert(key.into(), metadata);
    Some(Usage {
        context_tokens: field(first, "raw_prompt_token").or(input),
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: shared::subtract_tokens(input, cached),
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: reasoning,
        total_tokens: if continued.is_empty() {
            field(usage, "total_tokens")
        } else {
            shared::total_tokens(input, output, None)
        },
        cost: None,
        provider_metadata: Some(pm),
    })
}

pub(super) struct Parser {
    pub(super) label: String,
    pub(super) key: String,
    pub(super) lifecycle: Lifecycle,
    /// Requests started before the current one for this response.
    pub(super) hop: usize,
    pub(super) has_tool_calls: bool,
    /// The current request's latest usage (`interaction.status_update` or a continued `interaction.completed`).
    pub(super) usage: Option<Value>,
    /// The usage of each earlier request of the response.
    pub(super) continued_usage: Vec<Option<Value>>,
    pub(super) steps: BTreeMap<i64, Value>,
    pub(super) tools: ToolStream,
}

impl Parser {
    fn meta(&self, step: &Value) -> ProviderMetadata {
        let mut o = Object::new();
        let mut inner = Object::new();
        if let Some(s) = step.get("signature") {
            inner.insert("interactionSignature".into(), s.clone());
        }
        o.insert(self.key.clone(), Value::Object(inner));
        o
    }

    /// `blockID`: block ids of a continued request carry its hop, so they never collide with an earlier request's.
    fn block_id(&self, index: i64) -> String {
        if self.hop == 0 {
            index.to_string()
        } else {
            format!("{}:{index}", self.hop)
        }
    }

    fn err(message: impl Into<String>, body: &Value) -> AIError {
        AIError::invalid_output(ADAPTER, message).with_body(encode(body))
    }

    fn handle(&mut self, event: &Value) -> Result<Step, AIError> {
        let mut events = vec![];
        let invalid = || {
            AIError::invalid_output(ADAPTER, format!("Invalid {} stream event", self.label))
                .with_body(encode(event))
        };
        let kind = event
            .get("event_type")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let index = event.get("index").and_then(Value::as_i64);
        match kind {
            "step.start" => {
                let index = index.ok_or_else(invalid)?;
                let step = event
                    .get("step")
                    .filter(|s| s.get("type").map(Value::is_string).unwrap_or(false))
                    .ok_or_else(invalid)?
                    .clone();
                self.lifecycle.step_start(&mut events);
                let id = self.block_id(index);
                match step["type"].as_str().unwrap() {
                    "thought" => {
                        let meta = self.meta(&step);
                        self.lifecycle.reasoning_start(&mut events, &id, Some(meta));
                        for part in step
                            .get("summary")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                        {
                            let text = part.get("text").and_then(Value::as_str).unwrap_or("");
                            self.lifecycle.reasoning_delta(&mut events, &id, text, None);
                        }
                    }
                    "model_output" => {
                        self.lifecycle.text_start(&mut events, &id, None);
                        for part in step
                            .get("content")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                        {
                            let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                            if ptype != "text" {
                                return Err(Self::err(
                                    format!("Unsupported Interactions output: {ptype}"),
                                    &step,
                                ));
                            }
                            if let Some(t) = part
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|t| !t.is_empty())
                            {
                                self.lifecycle.text_delta(&mut events, &id, t, None);
                            }
                        }
                    }
                    "function_call" => {
                        let (Some(call_id), Some(name)) = (
                            step.get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty()),
                            step.get("name")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty()),
                        ) else {
                            return Err(Self::err(
                                "Interactions function call lacks id or name",
                                &step,
                            ));
                        };
                        let meta = self.meta(&step);
                        let input = match step.get("arguments").and_then(Value::as_object) {
                            Some(a) if !a.is_empty() => encode(&step["arguments"]),
                            _ => String::new(),
                        };
                        self.tools.start(
                            index,
                            PendingTool {
                                id: call_id.into(),
                                name: name.into(),
                                namespace: None,
                                input,
                                provider_executed: false,
                                provider_metadata: Some(meta.clone()),
                            },
                        );
                        events.push(LLMEvent::ToolInputStart {
                            id: call_id.into(),
                            name: name.into(),
                            namespace: None,
                            provider_executed: None,
                            provider_metadata: Some(meta),
                        });
                    }
                    other => {
                        return Err(Self::err(
                            format!("Unsupported Interactions step: {other}"),
                            &step,
                        ));
                    }
                }
                self.has_tool_calls |= step["type"] == "function_call";
                self.steps.insert(index, step);
            }
            "step.delta" => {
                let index = index.ok_or_else(invalid)?;
                let delta = event
                    .get("delta")
                    .filter(|d| d.get("type").map(Value::is_string).unwrap_or(false))
                    .ok_or_else(invalid)?
                    .clone();
                let Some(step) = self.steps.get(&index).cloned() else {
                    return Err(Self::err("Interactions delta without step.start", &delta));
                };
                let step_type = step.get("type").and_then(Value::as_str).unwrap_or("");
                let id = self.block_id(index);
                let dtype = delta["type"].as_str().unwrap();
                // A known delta must have its fields; an unknown one fails explicitly below, so new
                // output modalities never disappear from a successful response.
                let is_str = |v: Option<&Value>| v.map(Value::is_string).unwrap_or(false);
                let well_formed = match dtype {
                    "text" => is_str(delta.get("text")),
                    "arguments_delta" => is_str(delta.get("arguments")),
                    "thought_signature" => is_str(delta.get("signature")),
                    "thought_summary" => delta.get("content").is_some_and(|c| {
                        c.get("type").and_then(Value::as_str) == Some("text")
                            && is_str(c.get("text"))
                    }),
                    other => {
                        return Err(Self::err(
                            format!("Unsupported Interactions delta: {other}"),
                            &json!({"type": "unknown", "rawType": other}),
                        ));
                    }
                };
                if !well_formed {
                    return Err(invalid());
                }
                match dtype {
                    "text"
                        if step_type == "model_output"
                            && delta.get("text").map(Value::is_string).unwrap_or(false) =>
                    {
                        self.lifecycle.text_delta(
                            &mut events,
                            &id,
                            delta["text"].as_str().unwrap(),
                            None,
                        );
                    }
                    "thought_summary"
                        if step_type == "thought"
                            && delta
                                .get("content")
                                .and_then(|c| c.get("text"))
                                .map(Value::is_string)
                                .unwrap_or(false) =>
                    {
                        self.lifecycle.reasoning_delta(
                            &mut events,
                            &id,
                            delta["content"]["text"].as_str().unwrap(),
                            None,
                        );
                    }
                    "thought_signature"
                        if delta
                            .get("signature")
                            .map(Value::is_string)
                            .unwrap_or(false) =>
                    {
                        let mut next = step.clone();
                        next.as_object_mut()
                            .unwrap()
                            .insert("signature".into(), delta["signature"].clone());
                        let meta = self.meta(&next);
                        if let Some(tool) = self.tools.tools.get_mut(&StreamKey::Index(index)) {
                            tool.provider_metadata = Some(meta);
                        }
                        self.steps.insert(index, next);
                    }
                    "arguments_delta"
                        if step_type == "function_call"
                            && delta
                                .get("arguments")
                                .map(Value::is_string)
                                .unwrap_or(false) =>
                    {
                        self.tools.append_existing(
                            index,
                            delta["arguments"].as_str().unwrap(),
                            "Interactions arguments without function call",
                            &mut events,
                        )?;
                    }
                    other => {
                        return Err(Self::err(
                            format!("Unsupported Interactions delta: {other}"),
                            &delta,
                        ));
                    }
                }
            }
            "step.stop" => {
                let index = index.ok_or_else(invalid)?;
                let Some(step) = self.steps.get(&index).cloned() else {
                    return Err(AIError::invalid_output(
                        ADAPTER,
                        "Interactions step.stop without step.start",
                    ));
                };
                let id = self.block_id(index);
                match step.get("type").and_then(Value::as_str) {
                    Some("thought") => {
                        let meta = self.meta(&step);
                        self.lifecycle
                            .reasoning_end(&mut events, &id, Some(meta), None);
                    }
                    Some("model_output") => self.lifecycle.text_end(&mut events, &id, None, None),
                    _ => {
                        self.tools.finish(index, &mut events)?;
                    }
                }
            }
            // Google may add stream event types: unknown ones are ignored, while a malformed known
            // one still fails.
            "interaction.status_update" => {
                if let Some(usage) = event.get("usage").filter(|u| u.is_object()) {
                    self.usage = Some(usage.clone());
                }
            }
            "interaction.created" => {}
            "error" => {
                let raw = encode(event);
                // `{code?, error_type?, message?}`: a malformed field reads as absent.
                let error = event.get("error").filter(|e| e.is_object());
                let field = |k: &str| error.and_then(|e| e.get(k)).and_then(Value::as_str);
                let code = field("code").or_else(|| field("error_type"));
                let message = field("message")
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(String::from)
                    .or_else(|| provider_error_message(&raw).filter(|m| !m.is_empty()))
                    .unwrap_or_else(|| "Google Interactions stream error".into());
                return Err(failure_reason(
                    &self.label,
                    code,
                    message,
                    event.get("error").cloned(),
                    raw,
                ));
            }
            "interaction.completed" => {
                let interaction = event
                    .get("interaction")
                    .filter(|i| i.get("status").map(Value::is_string).unwrap_or(false))
                    .ok_or_else(invalid)?;
                let status = interaction["status"].as_str().unwrap();
                // `errors: [{code?, message?}]`
                let errors = match interaction.get("errors") {
                    None => vec![],
                    Some(Value::Array(errors))
                        if errors.iter().all(|e| {
                            e.as_object().is_some_and(|o| {
                                o.get("code").map(Value::is_string).unwrap_or(true)
                                    && o.get("message").map(Value::is_string).unwrap_or(true)
                            })
                        }) =>
                    {
                        errors.clone()
                    }
                    Some(_) => return Err(invalid()),
                };
                if status == CONTINUATION {
                    if let Some(usage) = interaction.get("usage").filter(|u| u.is_object()) {
                        self.usage = Some(usage.clone());
                    }
                    return Ok(Step::events(events));
                }
                if status == "failed" || status == "cancelled" {
                    let messages: Vec<&str> = errors
                        .iter()
                        .filter_map(|e| e.get("message").and_then(Value::as_str))
                        .filter(|m| !m.trim().is_empty())
                        .collect();
                    let coded = errors.iter().find(|e| {
                        e.get("code")
                            .and_then(Value::as_str)
                            .is_some_and(|c| !c.is_empty())
                    });
                    return Err(failure_reason(
                        &self.label,
                        coded.and_then(|e| e.get("code")).and_then(Value::as_str),
                        if messages.is_empty() {
                            format!("Google Interactions {status}")
                        } else {
                            messages.join("\n")
                        },
                        // The first coded error decides the classification; every message stays visible.
                        Some(coded.unwrap_or(interaction).clone()),
                        encode(event),
                    ));
                }
                let has_tool_calls = self.has_tool_calls;
                let normalized = match status {
                    "completed" if has_tool_calls => FinishReason::ToolCalls,
                    "completed" => FinishReason::Stop,
                    "requires_action" => FinishReason::ToolCalls,
                    "incomplete" => FinishReason::Length,
                    other => {
                        return Err(Self::err(
                            format!("Unexpected terminal Interactions status: {other}"),
                            event,
                        ));
                    }
                };
                self.tools.finish_all(&mut events)?;
                let usage = interaction
                    .get("usage")
                    .filter(|u| u.is_object())
                    .or(self.usage.as_ref());
                let usage = map_usage(usage, &self.key, &self.continued_usage);
                let mut inner = Object::new();
                if let Some(id) = interaction.get("id") {
                    inner.insert("interactionId".into(), id.clone());
                }
                let mut pm = Object::new();
                pm.insert(self.key.clone(), Value::Object(inner));
                self.lifecycle.finish(
                    &mut events,
                    FinishReasonDetails::raw(normalized, Some(status.into())),
                    usage,
                    Some(pm),
                );
                return Ok(Step::terminal(events));
            }
            _ => {}
        }
        Ok(Step::events(events))
    }
}

impl StreamParser for Parser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        let event = decode_json_frame(ADAPTER, &self.label, frame)?;
        self.handle(&event)
    }
    /// `NextRequest`: a request boundary, without another logical step or finish. Pending tool calls finish, open
    /// blocks end, and the next request numbers its blocks under a new hop.
    fn next_request(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        let mut events = vec![];
        self.tools.finish_all(&mut events)?;
        for (index, step) in std::mem::take(&mut self.steps) {
            let id = self.block_id(index);
            match step.get("type").and_then(Value::as_str) {
                Some("thought") => {
                    let meta = self.meta(&step);
                    self.lifecycle
                        .reasoning_end(&mut events, &id, Some(meta), None);
                }
                Some("model_output") => self.lifecycle.text_end(&mut events, &id, None, None),
                _ => {}
            }
        }
        self.hop += 1;
        self.tools = ToolStream::new(ADAPTER);
        self.continued_usage.push(self.usage.take());
        Ok(events)
    }
}

const RECOVERABLE_CODES: &[&str] = &[
    "MALFORMED_FUNCTION_CALL",
    "MALFORMED_TOOL_CALL",
    "UNEXPECTED_TOOL_CALL",
    "MALFORMED_RESPONSE",
];
const INVALID_OUTPUT_CODES: &[&str] = &[
    "MISSING_THOUGHT_SIGNATURE",
    "TOO_MANY_TOOL_CALLS",
    "NO_IMAGE",
];

/// `failureReason(route, code, message, data, rawBody)`: Gemini's output codes classify before the generic rules.
fn failure_reason(
    route: &str,
    code: Option<&str>,
    message: String,
    data: Option<Value>,
    raw_body: String,
) -> AIError {
    let normalized = code
        .map(|c| c.trim().to_uppercase().replace('-', "_"))
        .filter(|c| !c.is_empty());
    match normalized.as_deref() {
        Some(c) if RECOVERABLE_CODES.contains(&c) => {
            AIError::incomplete_stream(route, message).with_body(raw_body)
        }
        Some(c) if INVALID_OUTPUT_CODES.contains(&c) => {
            AIError::invalid_output(route, message).with_body(raw_body)
        }
        Some(c) if c == "CONTENT_BLOCKED" || crate::protocols::gemini::content_filtered(c) => {
            AIError::new(crate::error::ErrorKind::ContentPolicy, message).with_body(raw_body)
        }
        _ => classify_provider_failure(ProviderFailure {
            message,
            data,
            raw_body: Some(raw_body),
            ..Default::default()
        }),
    }
}
