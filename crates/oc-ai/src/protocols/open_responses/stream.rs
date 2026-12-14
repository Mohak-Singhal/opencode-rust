//! Decode Open Responses stream events and maintain response state.

use std::collections::{BTreeMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::super::lifecycle::Lifecycle;
use super::super::openai_freeform::{self as freeform, Custom};
use super::super::shared;
use super::super::tool_stream::ToolStream;
use super::super::{Step, StreamParser, decode_json_frame, route_label};
use super::{Adapter, decode_event, metadata_key};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::route::framing::Frame;
use crate::types::{LLMEvent, LLMRequest, ProviderMetadata, Usage};

mod finish;
mod items;
mod text;

pub fn map_usage(usage: Option<&Value>, key: &str) -> Option<Usage> {
    map_usage_in(usage, key, &[])
}

/// `mapUsage(usage, key, ...frames)`: the frames may carry GitHub Copilot's billing.
pub fn map_usage_in(usage: Option<&Value>, key: &str, frames: &[&Value]) -> Option<Usage> {
    let usage = usage.filter(|u| u.is_object())?;
    let u = |p: &[&str]| {
        crate::json::path(usage, p)
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
    };
    let input = u(&["input_tokens"]);
    let output = u(&["output_tokens"]);
    let cached = u(&["input_tokens_details", "cached_tokens"]);
    let write = u(&["input_tokens_details", "cache_write_tokens"]);
    let reasoning = u(&["output_tokens_details", "reasoning_tokens"]);
    let mut pm = Object::new();
    pm.insert(key.into(), usage.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: shared::subtract_tokens(
            input,
            shared::sum_tokens(&[cached, write]),
        ),
        cache_read_input_tokens: cached,
        cache_write_input_tokens: write,
        reasoning_tokens: reasoning,
        total_tokens: shared::total_tokens(input, output, u(&["total_tokens"])),
        cost: shared::reported_billing(usage, frames),
        provider_metadata: Some(pm),
    })
}

/// GitHub Copilot lists the filters that ran (`response.content_filters`); the blocking one names its rule in
/// `content_filter_raw`. A list that does not decode reads as empty.
fn content_filter_category(raw: Option<&Value>) -> Option<String> {
    let opt_str = |o: &Object, k: &str| o.get(k).is_none_or(Value::is_string);
    let rule_ok = |r: &Value| {
        r.as_object()
            .is_some_and(|r| opt_str(r, "action") && opt_str(r, "label"))
    };
    let filter_ok = |f: &Value| {
        f.as_object().is_some_and(|f| {
            opt_str(f, "source_type")
                && f.get("blocked").is_none_or(Value::is_boolean)
                && f.get("content_filter_raw")
                    .is_none_or(|r| r.as_array().is_some_and(|r| r.iter().all(rule_ok)))
        })
    };
    let filters = raw
        .and_then(Value::as_array)
        .filter(|a| a.iter().all(filter_ok))?;
    let blocked: Vec<&Value> = filters
        .iter()
        .filter(|f| f.get("blocked") == Some(&Value::Bool(true)))
        .collect();
    let filter = blocked
        .iter()
        .find(|f| f.get("source_type").and_then(Value::as_str) == Some("completion"))
        .or(blocked.first())?;
    filter
        .get("content_filter_raw")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|r| {
            r.get("action").and_then(Value::as_str) == Some("BLOCK")
                && r.get("result") == Some(&Value::Bool(true))
        })
        .and_then(|r| r.get("label").and_then(Value::as_str).map(String::from))
        .or_else(|| shared::content_filter_category(&[filter.get("content_filter_results")]))
}

const TERMINAL_TYPES: &[&str] = &[
    "error",
    "response.completed",
    "response.incomplete",
    "response.failed",
];

const STREAM_ITEM_KEYS: &[&str] = &[
    "type",
    "id",
    "call_id",
    "name",
    "namespace",
    "arguments",
    "encrypted_content",
];

/// Schema decode of a `StreamItem`: declared keys first, then the rest.
pub fn reorder_item(item: &Value) -> Value {
    let Some(o) = item.as_object() else {
        return item.clone();
    };
    let mut out = Object::new();
    for k in STREAM_ITEM_KEYS {
        if let Some(v) = o.get(*k) {
            out.insert((*k).into(), v.clone());
        }
    }
    for (k, v) in o {
        if !out.contains_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PartStatus {
    Active,
    CanConclude,
    Concluded,
}

#[derive(Debug, Clone)]
struct ReasoningItem {
    encrypted: Option<Value>,
    parts: BTreeMap<i64, PartStatus>,
    delta_indexes: HashSet<i64>,
}

pub struct ResponsesParser {
    provider: String,
    label: String,
    id: String,
    name: String,
    key: String,
    adapter: Adapter,
    completed_compactions: HashSet<String>,
    tools: ToolStream,
    custom: IndexMap<String, Custom>,
    has_function_call: bool,
    lifecycle: Lifecycle,
    output_items: BTreeMap<i64, String>,
    message: Option<(String, Option<Value>)>,
    reasoning_items: IndexMap<String, ReasoningItem>,
    completed_items: IndexSet<String>,
}

/// `rawInput`: a custom call item's raw text.
fn raw_input(item: &Value) -> String {
    item.get("input")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn mint(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn as_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(crate::json::js_number_string(n)),
        _ => None,
    }
}

/// `providerFailure(event, fallback)`.
pub fn provider_failure(event: &Value, fallback: &str) -> AIError {
    provider_failure_with_body(event, fallback, &encode(event))
}

/// `providerFailure(event, fallback, body)` with an explicit body (the WebSocket channel passes the frame).
pub fn provider_failure_with_body(event: &Value, fallback: &str, body: &str) -> AIError {
    let body = body.to_string();
    let raw = event
        .get("error")
        .filter(|v| !v.is_null())
        .or_else(|| event.get("response").and_then(|r| r.get("error")));
    let nested: Option<Object> = match raw {
        Some(Value::String(s)) => {
            let mut o = Object::new();
            o.insert("message".into(), json!(s));
            Some(o)
        }
        Some(Value::Object(o)) => Some(o.clone()),
        _ => None,
    };
    let message = as_text(event.get("message"))
        .or_else(|| as_text(nested.as_ref().and_then(|n| n.get("message"))));
    let code =
        as_text(event.get("code")).or_else(|| as_text(nested.as_ref().and_then(|n| n.get("code"))));
    let summary = match (&message, &code) {
        (Some(m), Some(c)) => Some(format!("{c}: {m}")),
        (Some(m), None) => Some(m.clone()),
        (None, Some(c)) => Some(c.clone()),
        _ => None,
    };
    let text = summary.clone().unwrap_or_else(|| {
        if body == "{}" {
            fallback.to_string()
        } else {
            body.clone()
        }
    });
    let status = event
        .get("status")
        .and_then(Value::as_f64)
        .or_else(|| event.get("status_code").and_then(Value::as_f64))
        .map(|s| s as u16);
    if event.get("type").and_then(Value::as_str) == Some("error")
        && event.get("error").is_none()
        && event.get("response").is_none()
        && summary.is_none()
        && status.is_none()
    {
        return AIError::provider_internal(text).with_body(body);
    }
    classify_provider_failure(ProviderFailure {
        message: text,
        status,
        raw_body: Some(body),
        ..Default::default()
    })
}

impl ResponsesParser {
    pub fn new(request: &LLMRequest, adapter: &Adapter) -> Self {
        Self {
            provider: request.model.provider.clone(),
            label: route_label(request),
            id: adapter.id.into(),
            name: adapter.name.into(),
            key: metadata_key(request),
            adapter: adapter.clone(),
            completed_compactions: HashSet::new(),
            tools: ToolStream::new(adapter.id),
            custom: freeform::tools(request),
            has_function_call: false,
            lifecycle: Lifecycle::new(),
            output_items: BTreeMap::new(),
            message: None,
            reasoning_items: IndexMap::new(),
            completed_items: IndexSet::new(),
        }
    }

    fn pm(&self, value: Value) -> ProviderMetadata {
        let mut o = Object::new();
        o.insert(self.key.clone(), value);
        o
    }

    fn err(&self, message: impl Into<String>) -> AIError {
        AIError::invalid_output(&self.id, message)
    }

    /// An item adopts the id already open in its output slot, since GitHub Copilot sends a different id on every
    /// event, including the item's own done event. Otherwise it keeps its id or gets a locally minted one.
    fn resolve_item(&self, item: &Value, index: Option<i64>) -> Value {
        let mut item = reorder_item(item);
        let slot = index.and_then(|i| self.output_items.get(&i).cloned());
        let own = item.get("id").and_then(Value::as_str).map(String::from);
        let id = slot.or(own).unwrap_or_else(|| {
            let prefix = match item.get("type").and_then(Value::as_str) {
                Some("message") => "msg",
                Some("reasoning") => "rs",
                Some("function_call") => "fc",
                Some("custom_tool_call") => "ctc",
                Some("compaction") => "cmp",
                _ => "item",
            };
            mint(prefix)
        });
        if let Some(o) = item.as_object_mut() {
            o.insert("id".into(), json!(id));
        }
        item
    }

    /// `normalize`: remap `item_id` via `output_index`, resolve item ids.
    fn normalize(&self, event: &Value) -> Value {
        let mut out = event.clone();
        let output_index = event.get("output_index").and_then(Value::as_i64);
        if let Some(obj) = out.as_object_mut() {
            if event.get("item_id").is_some() {
                let mapped = output_index.and_then(|i| self.output_items.get(&i).cloned());
                if let Some(m) = mapped {
                    obj.insert("item_id".into(), json!(m));
                }
            }
            if let Some(item) = event.get("item").filter(|i| i.is_object()) {
                obj.insert("item".into(), self.resolve_item(item, output_index));
            }
        }
        out
    }

    fn text_meta(&self, id: &str, phase: &Option<Value>) -> ProviderMetadata {
        let mut o = Object::new();
        o.insert("itemId".into(), json!(id));
        if let Some(p) = phase {
            o.insert("phase".into(), p.clone());
        }
        self.pm(Value::Object(o))
    }
}

impl ResponsesParser {
    /// Base step over a normalized event.
    fn base_step(&mut self, event: &Value, events: &mut Vec<LLMEvent>) -> Result<(), AIError> {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let item_id = event
            .get("item_id")
            .and_then(Value::as_str)
            .map(String::from);
        let missing =
            |k: &str| AIError::invalid_output(&self.id, format!("{k} is missing item_id"));
        match kind.as_str() {
            "response.output_text.delta" | "response.output_text.done" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                if kind.ends_with("delta") {
                    self.on_output_text_delta(
                        event.get("delta").and_then(Value::as_str),
                        &id,
                        events,
                    );
                } else {
                    self.on_output_text_done(
                        event.get("text").and_then(Value::as_str),
                        &id,
                        events,
                    );
                }
            }
            "response.refusal.delta" | "response.refusal.done" => {
                let value = if kind.ends_with("delta") {
                    event.get("delta")
                } else {
                    event.get("refusal")
                };
                let (Some(id), Some(value)) = (item_id, value.and_then(Value::as_str)) else {
                    return Err(self.err(format!("{kind} is malformed")));
                };
                if kind.ends_with("delta") {
                    self.on_output_text_delta(Some(value), &id, events);
                } else {
                    self.on_output_text_done(Some(value), &id, events);
                }
            }
            "response.reasoning.delta" | "response.reasoning_summary_text.delta" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                self.on_reasoning_delta(
                    event,
                    &id,
                    event.get("delta").and_then(Value::as_str),
                    events,
                );
            }
            "response.reasoning_text.delta" if self.adapter.reasoning_text_delta => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                self.on_reasoning_delta(
                    event,
                    &id,
                    event.get("delta").and_then(Value::as_str),
                    events,
                );
            }
            "response.reasoning.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                self.on_reasoning_done(event, &id, events);
            }
            "response.reasoning_summary_part.added" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                if let Some(index) = event.get("summary_index").and_then(Value::as_i64) {
                    self.start_summary_part(&id, index, events);
                }
            }
            "response.reasoning_summary_part.done" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                if let Some(index) = event.get("summary_index").and_then(Value::as_i64) {
                    self.on_summary_part_done(&id, index);
                }
            }
            "response.output_item.added" => {
                let item = event.get("item").filter(|i| i.is_object());
                if let Some(item) = item {
                    let id = item.get("id").and_then(Value::as_str).unwrap_or("");
                    if item.get("type").and_then(Value::as_str) == Some("reasoning")
                        && !self.reasoning_items.contains_key(id)
                        && !self.lifecycle.reasoning.is_empty()
                    {
                        return Err(self.err(format!(
                            "{kind} started reasoning before the previous item ended"
                        )));
                    }
                    if let Some(index) = event.get("output_index").and_then(Value::as_i64) {
                        self.output_items.insert(index, id.to_string());
                    }
                    let item = item.clone();
                    self.on_output_item_added(&item, events);
                }
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                self.on_arguments(event, &id, events)?;
            }
            "response.custom_tool_call_input.delta" => {
                let id = item_id.ok_or_else(|| missing(&kind))?;
                // Raw text re-encoded as a JSON-argument delta of the call's field.
                let delta = freeform::stream_delta(
                    event.get("delta").and_then(Value::as_str).unwrap_or(""),
                );
                let as_arguments = json!({"type": "response.function_call_arguments.delta", "item_id": id, "delta": delta});
                self.on_arguments(&as_arguments, &id, events)?;
            }
            "response.output_item.done" => {
                if let Some(item) = event.get("item").filter(|i| i.is_object()).cloned() {
                    self.on_output_item_done(&item, events)?;
                }
            }
            "response.completed" | "response.incomplete" => {
                self.on_response_finish(event, events)?
            }
            "response.failed" => {
                return Err(provider_failure(
                    event,
                    &format!("{} response failed", self.name),
                ));
            }
            "error" => {
                return Err(provider_failure(
                    event,
                    &format!("{} stream error", self.name),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// Adapter step: hosted tools, then base handling; Meta extras.
    fn on_event(&mut self, event: &Value, events: &mut Vec<LLMEvent>) -> Result<(), AIError> {
        let is_done =
            event.get("type").and_then(Value::as_str) == Some("response.output_item.done");
        if is_done && let Some(item) = event.get("item").filter(|i| i.is_object()) {
            let item = item.clone();
            if self.hosted_done(&item, events)? {
                return Ok(());
            }
        }
        let start = events.len();
        self.base_step(event, events)?;
        if self.adapter.meta
            && is_done
            && let Some(item) = event
                .get("item")
                .filter(|i| i.get("type").and_then(Value::as_str) == Some("message"))
        {
            let content = item.get("content").and_then(Value::as_array);
            let Some(content) = content else {
                return Err(self
                    .err("Meta returned invalid message annotations")
                    .with_body(encode(event)));
            };
            let annotations: Vec<Value> = content
                .iter()
                .flat_map(|p| {
                    p.get("annotations")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect();
            if !annotations.is_empty() {
                for e in &mut events[start..] {
                    if let LLMEvent::TextEnd {
                        provider_metadata, ..
                    } = e
                    {
                        let mut pm = provider_metadata.clone().unwrap_or_default();
                        let mut inner = pm
                            .get(&self.key)
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        inner.insert("annotations".into(), Value::Array(annotations.clone()));
                        pm.insert(self.key.clone(), Value::Object(inner));
                        *provider_metadata = Some(pm);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn handle(&mut self, raw: &Value) -> Result<Vec<LLMEvent>, AIError> {
        let mut events = vec![];
        let event = self.normalize(raw);
        if self.adapter.meta {
            let is_done =
                event.get("type").and_then(Value::as_str) == Some("response.output_item.done");
            if is_done
                && let Some(id) = event
                    .get("item")
                    .and_then(|i| i.get("id"))
                    .and_then(Value::as_str)
                && self.completed_items.contains(id)
            {
                return Ok(events);
            }
            if event.get("type").and_then(Value::as_str) == Some("response.completed") {
                let output = event
                    .get("response")
                    .and_then(|r| r.get("output"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let original_items = self.output_items.clone();
                for (index, item) in output.iter().enumerate() {
                    let done_raw = json!({"type": "response.output_item.done", "item": item, "output_index": index});
                    let done = self.normalize(&done_raw);
                    let Some(id) = done
                        .get("item")
                        .and_then(|i| i.get("id"))
                        .and_then(Value::as_str)
                        .map(String::from)
                    else {
                        continue;
                    };
                    if self.completed_items.contains(&id)
                        || original_items
                            .get(&(index as i64))
                            .map(|o| self.completed_items.contains(o))
                            .unwrap_or(false)
                    {
                        continue;
                    }
                    self.on_event(&done, &mut events)?;
                    self.completed_items.insert(id);
                }
            }
            self.on_event(&event, &mut events)?;
            if is_done
                && let Some(id) = event
                    .get("item")
                    .and_then(|i| i.get("id"))
                    .and_then(Value::as_str)
            {
                self.completed_items.insert(id.into());
            }
            return Ok(events);
        }
        self.on_event(&event, &mut events)?;
        Ok(events)
    }
}

impl StreamParser for ResponsesParser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        let event = decode_event(decode_json_frame(&self.id, &self.label, frame)?);
        if !event.get("type").map(Value::is_string).unwrap_or(false) {
            return Err(AIError::invalid_output(
                &self.id,
                format!("Invalid {} stream event", self.label),
            )
            .with_body(encode(&event)));
        }
        let terminal =
            TERMINAL_TYPES.contains(&event.get("type").and_then(Value::as_str).unwrap_or(""));
        let events = self.handle(&event)?;
        Ok(Step { events, terminal })
    }
}
