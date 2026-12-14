//! Mistral chat stream parsing: finish reasons, usage, thinking units and the SSE parser.

use super::ADAPTER;
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::shared::{self, is_valid_mistral_id, mistral_hash};
use crate::protocols::tool_stream::{StreamKey, ToolStream};
use crate::protocols::{Step, StreamParser, decode_json_frame, route_label};
use crate::route::framing::Frame;
use crate::types::*;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------------------------
// Stream parsing
// ---------------------------------------------------------------------------------------------

fn map_finish(reason: &str) -> FinishReason {
    match reason {
        "stop" => FinishReason::Stop,
        "length" | "model_length" => FinishReason::Length,
        "tool_calls" => FinishReason::ToolCalls,
        "content_filter" => FinishReason::ContentFilter,
        "error" | "network_error" => FinishReason::Error,
        _ => FinishReason::Unknown,
    }
}

fn map_usage(usage: &Value) -> Option<Usage> {
    if !usage.is_object() {
        return None;
    }
    let u = |p: &[&str]| {
        crate::json::path(usage, p)
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
    };
    let input = u(&["prompt_tokens"]);
    let reported = u(&["num_cached_tokens"])
        .or_else(|| u(&["prompt_tokens_details", "cached_tokens"]))
        .or_else(|| u(&["prompt_token_details", "cached_tokens"]));
    let cached = match (input, reported) {
        (Some(i), Some(r)) => Some(r.min(i)),
        _ => None,
    };
    let output = u(&["completion_tokens"]);
    let mut pm = Object::new();
    pm.insert("mistral".into(), usage.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: shared::subtract_tokens(input, cached),
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: None,
        total_tokens: shared::total_tokens(input, output, u(&["total_tokens"])),
        cost: None,
        provider_metadata: Some(pm),
    })
}

fn thinking_units(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::String(s)) => vec![json!({"type": "text", "text": s})],
        Some(Value::Array(items)) => items
            .iter()
            .filter(|u| {
                u.is_object()
                    && u.get("type").map(Value::is_string).unwrap_or(true)
                    && u.get("text").map(Value::is_string).unwrap_or(true)
            })
            .cloned()
            .collect(),
        _ => vec![],
    }
}

fn thinking_text(units: &[Value]) -> String {
    units
        .iter()
        .filter_map(|u| u.get("text").and_then(Value::as_str))
        .collect()
}

struct Active {
    reasoning: bool,
    id: String,
    thinking: Option<Object>,
    units: Vec<Value>,
}

#[derive(Clone)]
struct Pending {
    id: String,
    input: String,
}

pub struct MistralParser {
    label: String,
    tools: ToolStream,
    pending: IndexMap<StreamKey, Pending>,
    tool_ids: HashMap<String, String>,
    used_ids: HashSet<String>,
    completed: Vec<LLMEvent>,
    latest_key: Option<StreamKey>,
    generated: u64,
    lifecycle: Lifecycle,
    active: Option<Active>,
    next_content: u64,
    usage: Option<Usage>,
    finish: Option<FinishReasonDetails>,
}

impl MistralParser {
    pub fn new(request: &LLMRequest) -> Self {
        Self {
            label: route_label(request),
            tools: ToolStream::new(ADAPTER),
            pending: IndexMap::new(),
            tool_ids: HashMap::new(),
            used_ids: HashSet::new(),
            completed: vec![],
            latest_key: None,
            generated: 0,
            lifecycle: Lifecycle::new(),
            active: None,
            next_content: 0,
            usage: None,
            finish: None,
        }
    }

    fn close_active(&mut self, events: &mut Vec<LLMEvent>) {
        let Some(active) = self.active.take() else {
            return;
        };
        if !active.reasoning {
            self.lifecycle.text_end(events, &active.id, None, None);
            return;
        }
        let mut thinking = active.thinking.clone().unwrap_or_default();
        thinking.insert("type".into(), json!("thinking"));
        thinking.insert("thinking".into(), Value::Array(active.units.clone()));
        let mut meta = Object::new();
        meta.insert(
            "mistral".into(),
            json!({"thinking": Value::Object(thinking)}),
        );
        self.lifecycle.reasoning_end(
            events,
            &active.id,
            Some(meta),
            Some(thinking_text(&active.units)),
        );
    }

    fn append_text(&mut self, events: &mut Vec<LLMEvent>, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.active.as_ref().map(|a| a.reasoning).unwrap_or(false) {
            self.close_active(events);
        }
        if self.active.is_none() {
            self.active = Some(Active {
                reasoning: false,
                id: format!("text-{}", self.next_content),
                thinking: None,
                units: vec![],
            });
            self.next_content += 1;
        }
        let id = self
            .active
            .as_ref()
            .expect("active was set just above")
            .id
            .clone();
        self.lifecycle.text_delta(events, &id, text, None);
    }

    fn append_thinking(&mut self, events: &mut Vec<LLMEvent>, part: &Value) {
        if self.active.as_ref().map(|a| !a.reasoning).unwrap_or(false) {
            self.close_active(events);
        }
        if self.active.is_none() {
            self.active = Some(Active {
                reasoning: true,
                id: format!("reasoning-{}", self.next_content),
                thinking: None,
                units: vec![],
            });
            self.next_content += 1;
        }
        let units = thinking_units(part.get("thinking"));
        let text = thinking_text(&units);
        let active = self.active.as_mut().expect("active was set just above");
        active.units.extend(units);
        let mut thinking = active.thinking.clone().unwrap_or_default();
        // decoded part order: type, text?, thinking?, rest
        let mut decoded = Object::new();
        if let Some(o) = part.as_object() {
            for k in ["type", "text", "thinking"] {
                if let Some(v) = o.get(k) {
                    decoded.insert(k.into(), v.clone());
                }
            }
            for (k, v) in o {
                if !decoded.contains_key(k) {
                    decoded.insert(k.clone(), v.clone());
                }
            }
        }
        for (k, v) in decoded {
            thinking.insert(k, v);
        }
        thinking.insert("type".into(), json!("thinking"));
        thinking.insert("thinking".into(), json!([]));
        active.thinking = Some(thinking);
        let id = active.id.clone();
        if text.is_empty() {
            self.lifecycle.reasoning_start(events, &id, None);
        } else {
            self.lifecycle.reasoning_delta(events, &id, &text, None);
        }
    }

    fn normalize_id(&mut self, source: &str) -> String {
        if is_valid_mistral_id(source) {
            self.used_ids.insert(source.into());
            return source.into();
        }
        if let Some(prev) = self.tool_ids.get(source) {
            return prev.clone();
        }
        let mut attempt = 0;
        let mut id = mistral_hash(source);
        while self.used_ids.contains(&id) {
            attempt += 1;
            id = mistral_hash(&format!("{source}:{attempt}"));
        }
        self.tool_ids.insert(source.into(), id.clone());
        self.used_ids.insert(id.clone());
        id
    }

    fn append_tools(
        &mut self,
        events: &mut Vec<LLMEvent>,
        deltas: &[Value],
    ) -> Result<(), AIError> {
        if deltas.is_empty() {
            return Ok(());
        }
        self.close_active(events);
        let count = deltas.len();
        for (position, delta) in deltas.iter().enumerate() {
            let wire = delta
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let provided = wire.filter(|w| *w != "null").map(String::from);
            let key: StreamKey = match delta.get("index").and_then(Value::as_i64) {
                Some(i) => StreamKey::Index(i),
                None => match &provided {
                    Some(p) => StreamKey::Id(format!("id:{p}")),
                    None if count > 1 => StreamKey::Id(format!("position:{position}")),
                    None => self
                        .latest_key
                        .clone()
                        .unwrap_or_else(|| StreamKey::Id(format!("missing:{}", self.generated))),
                },
            };
            let existing = self.tools.get(&key).cloned();
            let pending = self.pending.get(&key).cloned();
            let key_string = match &key {
                StreamKey::Index(i) => i.to_string(),
                StreamKey::Id(s) => s.clone(),
            };
            let source = provided
                .clone()
                .unwrap_or_else(|| format!("generated:{key_string}"));
            let id = match (&existing, &pending) {
                (Some(e), _) => e.id.clone(),
                (None, Some(p)) => p.id.clone(),
                _ => self.normalize_id(&source),
            };
            let fname = delta
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let name = existing
                .as_ref()
                .map(|e| e.name.clone())
                .or_else(|| fname.map(String::from));
            let args = match delta.get("function").and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                None | Some(Value::Null) => String::new(),
                Some(other) => encode(other),
            };
            let text = format!(
                "{}{}",
                pending.as_ref().map(|p| p.input.as_str()).unwrap_or(""),
                args
            );
            let Some(name) = name else {
                let increment = provided.is_none() && pending.is_none();
                self.pending
                    .insert(key.clone(), Pending { id, input: text });
                self.latest_key = Some(key);
                if increment {
                    self.generated += 1;
                }
                continue;
            };
            let mut out = vec![];
            self.tools.append_or_start(
                key.clone(),
                Some(&id),
                Some(&name),
                &text,
                None,
                "Mistral Chat tool call delta is missing a name",
                &mut out,
            )?;
            if !out.is_empty() {
                self.lifecycle.step_start(events);
            }
            events.extend(out);
            self.pending.shift_remove(&key);
            self.latest_key = Some(key);
            if provided.is_none() && existing.is_none() && pending.is_none() {
                self.generated += 1;
            }
        }
        Ok(())
    }

    fn handle(&mut self, event: &Value) -> Result<Vec<LLMEvent>, AIError> {
        if let Some(error) = event.get("error").filter(|e| !e.is_null()) {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let status = error.get("code").and_then(Value::as_u64).map(|c| c as u16);
            return Err(classify_provider_failure(ProviderFailure {
                message,
                status,
                raw_body: Some(encode(event)),
                ..Default::default()
            }));
        }
        let mut events = vec![];
        let usage = event
            .get("usage")
            .filter(|u| !u.is_null())
            .and_then(map_usage)
            .or_else(|| self.usage.clone());
        let choice = event
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first());
        let delta = choice
            .and_then(|c| c.get("delta"))
            .filter(|d| d.is_object());
        if self.finish.is_some() {
            let late = match delta.and_then(|d| d.get("content")) {
                Some(Value::String(s)) => !s.is_empty(),
                Some(Value::Array(a)) => !a.is_empty(),
                _ => false,
            } || delta
                .and_then(|d| d.get("tool_calls"))
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter().any(|t| {
                        t.get("id").map(crate::json::truthy).unwrap_or(false)
                            || t.get("function")
                                .and_then(|f| f.get("name"))
                                .map(crate::json::truthy)
                                .unwrap_or(false)
                            || t.get("function")
                                .map(|f| f.get("arguments").is_some())
                                .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if late {
                return Err(AIError::invalid_output(
                    ADAPTER,
                    "Mistral Chat received content after the finish reason",
                )
                .with_body(encode(event)));
            }
            self.usage = usage;
            return Ok(events);
        }
        match delta.and_then(|d| d.get("content")) {
            Some(Value::String(s)) => self.append_text(&mut events, s),
            Some(Value::Array(parts)) => {
                for part in parts {
                    match part.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let t = part
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            self.append_text(&mut events, &t);
                        }
                        Some("thinking") => self.append_thinking(&mut events, part),
                        _ => self.close_active(&mut events),
                    }
                }
            }
            _ => {}
        }
        let deltas = delta
            .and_then(|d| d.get("tool_calls"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        self.append_tools(&mut events, &deltas)?;
        let Some(raw) = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            self.usage = usage;
            return Ok(events);
        };
        let normalized = map_finish(raw);
        if normalized == FinishReason::Error {
            let message = format!("Mistral Chat stopped with {raw}");
            let err = if raw == "network_error" {
                AIError::provider_internal(message)
            } else {
                AIError::unknown_provider(message)
            };
            return Err(err.with_body(encode(event)));
        }
        let incomplete = matches!(
            normalized,
            FinishReason::Length | FinishReason::ContentFilter
        );
        if !incomplete && !self.pending.is_empty() {
            return Err(AIError::invalid_output(
                ADAPTER,
                "Mistral Chat tool call delta is missing a name",
            )
            .with_body(encode(event)));
        }
        if !incomplete && !self.tools.is_empty() {
            let mut out = vec![];
            self.tools.finish_all(&mut out)?;
            self.completed = out;
        }
        self.usage = usage;
        self.finish = Some(FinishReasonDetails::raw(normalized, Some(raw.into())));
        Ok(events)
    }
}

impl StreamParser for MistralParser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        if let Frame::Text(t) = frame
            && t == "[DONE]"
        {
            return Ok(Step::terminal(vec![]));
        }
        let event = decode_json_frame(ADAPTER, &self.label, frame)?;
        Ok(Step::events(self.handle(&event)?))
    }

    fn on_halt(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        let Some(finish) = self.finish.clone() else {
            return Err(AIError::incomplete_stream(
                ADAPTER,
                "Mistral Chat stream ended without finish_reason",
            ));
        };
        let mut events = vec![];
        self.close_active(&mut events);
        let completed = std::mem::take(&mut self.completed);
        if !completed.is_empty() {
            self.lifecycle.step_start(&mut events);
        }
        let has_call = completed
            .iter()
            .any(|e| matches!(e, LLMEvent::ToolCall { .. }));
        events.extend(completed);
        let mut reason = finish;
        if reason.normalized == FinishReason::Stop && has_call {
            reason.normalized = FinishReason::ToolCalls;
        }
        self.lifecycle
            .finish(&mut events, reason, self.usage.clone(), None);
        Ok(events)
    }
}
