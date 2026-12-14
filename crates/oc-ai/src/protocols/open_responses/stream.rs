//! Decode Open Responses stream events and maintain response state.

use std::collections::{BTreeMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::super::lifecycle::Lifecycle;
use super::super::openai_freeform::{self as freeform, Custom};
use super::super::shared;
use super::super::tool_stream::{PendingTool, StreamKey, ToolStream};
use super::super::{Step, StreamParser, decode_json_frame, route_label};
use super::{Adapter, decode_event, message_phase, metadata_key};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::route::framing::Frame;
use crate::types::*;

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
        item.as_object_mut().unwrap().insert("id".into(), json!(id));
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

    fn on_output_text_delta(&mut self, delta: Option<&str>, id: &str, events: &mut Vec<LLMEvent>) {
        let Some(delta) = delta.filter(|d| !d.is_empty()) else {
            return;
        };
        let Some((mid, phase)) = self.message.clone() else {
            return;
        };
        if mid != id {
            return;
        }
        let meta = self.text_meta(id, &phase);
        self.lifecycle.text_start(events, id, Some(meta));
        self.lifecycle.text_delta(events, id, delta, None);
    }

    fn on_output_text_done(&mut self, text: Option<&str>, id: &str, events: &mut Vec<LLMEvent>) {
        if self.message.as_ref().map(|m| m.0 == id).unwrap_or(false) {
            if self.lifecycle.is_text_open(id) || text.is_none() {
                return;
            }
            self.on_output_text_delta(text, id, events);
            return;
        }
        self.lifecycle.text_end(events, id, None, None);
    }

    fn reasoning_meta(&self, id: &str, encrypted: Option<&Value>) -> ProviderMetadata {
        self.pm(json!({"itemId": id, "reasoningEncryptedContent": encrypted.cloned().unwrap_or(Value::Null)}))
    }

    fn start_summary_part(&mut self, item_id: &str, index: i64, events: &mut Vec<LLMEvent>) {
        let Some(item) = self.reasoning_items.get(item_id).cloned() else {
            return;
        };
        if index == 0 || item.parts.contains_key(&index) {
            return;
        }
        for (i, status) in &item.parts {
            if *status != PartStatus::Concluded {
                let meta = self.pm(json!({"itemId": item_id}));
                self.lifecycle
                    .reasoning_end(events, &format!("{item_id}:{i}"), Some(meta), None);
            }
        }
        let meta = self.reasoning_meta(item_id, item.encrypted.as_ref());
        self.lifecycle
            .reasoning_start(events, &format!("{item_id}:{index}"), Some(meta));
        let entry = self.reasoning_items.get_mut(item_id).unwrap();
        for status in entry.parts.values_mut() {
            *status = PartStatus::Concluded;
        }
        entry.parts.insert(index, PartStatus::Active);
    }

    fn on_reasoning_delta(
        &mut self,
        event: &Value,
        item_id: &str,
        delta: Option<&str>,
        events: &mut Vec<LLMEvent>,
    ) {
        let Some(delta) = delta.filter(|d| !d.is_empty()) else {
            return;
        };
        let Some(item) = self.reasoning_items.get(item_id) else {
            return;
        };
        let index = event
            .get("summary_index")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if item.parts.get(&index) == Some(&PartStatus::Concluded) {
            return;
        }
        self.start_summary_part(item_id, index, events);
        if !self.reasoning_items.contains_key(item_id) {
            return;
        }
        self.lifecycle
            .reasoning_delta(events, &format!("{item_id}:{index}"), delta, None);
        self.reasoning_items
            .get_mut(item_id)
            .unwrap()
            .delta_indexes
            .insert(index);
    }

    fn on_reasoning_done(&mut self, event: &Value, item_id: &str, events: &mut Vec<LLMEvent>) {
        let Some(item) = self.reasoning_items.get(item_id) else {
            return;
        };
        let Some(text) = event.get("text").and_then(Value::as_str) else {
            return;
        };
        let index = event
            .get("summary_index")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if item.delta_indexes.contains(&index) {
            return;
        }
        self.on_reasoning_delta(event, item_id, Some(text), events);
    }

    fn on_output_item_added(&mut self, item: &Value, events: &mut Vec<LLMEvent>) {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                let phase = message_phase(item.get("phase"));
                let open: Vec<String> = self
                    .lifecycle
                    .text
                    .iter()
                    .filter(|t| **t != id)
                    .cloned()
                    .collect();
                for t in open {
                    let open_phase = self
                        .message
                        .as_ref()
                        .filter(|m| m.0 == t)
                        .and_then(|m| m.1.clone());
                    let meta = self.text_meta(&t, &open_phase);
                    self.lifecycle.text_end(events, &t, Some(meta), None);
                }
                let phase = if phase.is_none()
                    && self.message.as_ref().map(|m| m.0 == id).unwrap_or(false)
                {
                    self.message.as_ref().unwrap().1.clone()
                } else {
                    phase
                };
                self.message = Some((id, phase));
            }
            Some("reasoning") => {
                if self.reasoning_items.contains_key(&id) {
                    return;
                }
                let encrypted = item.get("encrypted_content").cloned();
                let meta = self.reasoning_meta(&id, encrypted.as_ref());
                self.lifecycle
                    .reasoning_start(events, &format!("{id}:0"), Some(meta));
                let mut parts = BTreeMap::new();
                parts.insert(0, PartStatus::Active);
                self.reasoning_items.insert(
                    id,
                    ReasoningItem {
                        encrypted,
                        parts,
                        delta_indexes: HashSet::new(),
                    },
                );
            }
            Some(kind @ ("function_call" | "custom_tool_call")) => {
                let Some(call_id) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };
                let key = StreamKey::Id(id.clone());
                if self.tools.contains(&key) {
                    return;
                }
                let custom = kind == "custom_tool_call";
                let meta = self.pm(freeform::metadata(&id, custom));
                self.lifecycle.step_start(events);
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                let tool = PendingTool {
                    id: call_id.into(),
                    name: name.into(),
                    namespace: item
                        .get("namespace")
                        .and_then(Value::as_str)
                        .map(String::from),
                    input: if custom {
                        String::new()
                    } else {
                        item.get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into()
                    },
                    provider_executed: false,
                    provider_metadata: Some(meta.clone()),
                };
                events.push(LLMEvent::ToolInputStart {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: tool.namespace.clone(),
                    provider_executed: None,
                    provider_metadata: Some(meta),
                });
                self.tools.start(key.clone(), tool);
                // Custom calls stream raw text; open the JSON fragment of the call's field.
                if custom {
                    let opening = freeform::stream_start(self.custom.get(name), &raw_input(item));
                    self.tools.append(key, &opening, events);
                }
            }
            _ => {}
        }
    }

    fn on_summary_part_done(&mut self, item_id: &str, index: i64) {
        if let Some(item) = self.reasoning_items.get_mut(item_id)
            && item.parts.get(&index) == Some(&PartStatus::Active)
        {
            item.parts.insert(index, PartStatus::CanConclude);
        }
    }

    fn on_arguments(
        &mut self,
        event: &Value,
        item_id: &str,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        let key = StreamKey::Id(item_id.into());
        let Some(tool) = self.tools.get(&key).cloned() else {
            return Ok(());
        };
        let is_done = event.get("type").and_then(Value::as_str)
            == Some("response.function_call_arguments.done");
        let final_args = if is_done {
            event.get("arguments").and_then(Value::as_str)
        } else {
            None
        };
        if is_done && final_args.is_none() {
            return Ok(());
        }
        if let Some(f) = final_args
            && !f.starts_with(&tool.input)
        {
            let mut t = tool.clone();
            t.input = f.into();
            self.tools.start(key, t);
            return Ok(());
        }
        let delta = match final_args {
            None => event
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            Some(f) => f[tool.input.len()..].to_string(),
        };
        if delta.is_empty() {
            return Ok(());
        }
        let mut out = vec![];
        let name = self.name.clone();
        self.tools.append_existing(
            key,
            &delta,
            &format!("{name} tool argument delta is missing its tool call"),
            &mut out,
        )?;
        if !out.is_empty() {
            self.lifecycle.step_start(events);
        }
        events.extend(out);
        Ok(())
    }

    fn hosted_done(&mut self, item: &Value, events: &mut Vec<LLMEvent>) -> Result<bool, AIError> {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(tool) = self
            .adapter
            .hosted_tools
            .iter()
            .find(|t| t.item_type == item_type)
            .cloned()
        else {
            return Ok(false);
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let meta = self.pm(json!({"itemId": id}));
        self.lifecycle.step_start(events);
        let result = match tool.result {
            Some(f) => f(&self.id, item)?,
            None => match item.get("error") {
                Some(e) if !e.is_null() => ToolResultValue::Error(e.clone()),
                _ => ToolResultValue::Json(item.clone()),
            },
        };
        events.push(LLMEvent::ToolCall {
            id: id.clone(),
            name: tool.name.into(),
            namespace: None,
            input: (tool.input)(item),
            provider_executed: Some(true),
            provider_metadata: Some(meta.clone()),
        });
        events.push(LLMEvent::ToolResult {
            id,
            name: tool.name.into(),
            namespace: None,
            result,
            output: None,
            provider_executed: Some(true),
            provider_metadata: Some(meta),
        });
        Ok(true)
    }

    fn on_output_item_done(
        &mut self,
        item: &Value,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match item.get("type").and_then(Value::as_str) {
            Some("compaction") => {
                let Some(enc) = item.get("encrypted_content").and_then(Value::as_str) else {
                    return Err(self.err("Compaction output is missing its encrypted content"));
                };
                if self.completed_compactions.contains(&id) {
                    return Ok(());
                }
                self.lifecycle.step_start(events);
                events.push(LLMEvent::Compaction(CompactionPart {
                    provider: self.provider.clone(),
                    id: Some(id.clone()),
                    encrypted: Some(enc.into()),
                    text: None,
                }));
                self.completed_compactions.insert(id);
            }
            Some("message") => {
                let active = self.message.as_ref().map(|m| m.0 == id).unwrap_or(false);
                let item_phase = message_phase(item.get("phase"));
                let phase = if item_phase.is_none() && active {
                    self.message.as_ref().unwrap().1.clone()
                } else {
                    item_phase
                };
                let mut content: Vec<String> = vec![];
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    match part.get("type").and_then(Value::as_str) {
                        Some("output_text") => {
                            if let Some(t) = part.get("text").and_then(Value::as_str) {
                                content.push(t.into());
                            }
                        }
                        Some("refusal") => {
                            if let Some(t) = part.get("refusal").and_then(Value::as_str) {
                                content.push(t.into());
                            }
                        }
                        _ => {}
                    }
                }
                let text = if content.is_empty() {
                    None
                } else {
                    Some(content.concat())
                };
                let meta = self.text_meta(&id, &phase);
                if text.as_ref().map(|t| !t.is_empty()).unwrap_or(false) {
                    self.lifecycle.text_start(events, &id, Some(meta.clone()));
                }
                self.lifecycle.text_end(events, &id, Some(meta), text);
                if active {
                    self.message = None;
                }
            }
            Some(kind @ ("function_call" | "custom_tool_call")) => {
                let (Some(call_id), Some(name)) = (
                    item.get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty()),
                    item.get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty()),
                ) else {
                    return Ok(());
                };
                let custom = kind == "custom_tool_call";
                let mut meta = self.pm(freeform::metadata(&id, custom));
                let key = StreamKey::Id(id.clone());
                let registered = self.tools.contains(&key);
                let mut finished = vec![];
                let input = if custom {
                    let declared = self.custom.get(name).cloned();
                    let raw = raw_input(item);
                    freeform::close(
                        &mut self.tools,
                        std::slice::from_ref(&key),
                        Some((declared.as_ref(), &raw)),
                        &mut finished,
                    );
                    let (parsed, header) = freeform::parse(declared.as_ref(), &raw);
                    if let Some(header) = header
                        && let Some(inner) = meta.get_mut(&self.key).and_then(Value::as_object_mut)
                    {
                        inner.insert("header".into(), json!(header));
                    }
                    Some(parsed)
                } else {
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .map(String::from)
                };
                if !registered {
                    self.tools.start(
                        key.clone(),
                        PendingTool {
                            id: call_id.into(),
                            name: name.into(),
                            namespace: item
                                .get("namespace")
                                .and_then(Value::as_str)
                                .map(String::from),
                            input: String::new(),
                            provider_executed: false,
                            provider_metadata: Some(meta.clone()),
                        },
                    );
                }
                if let Some(header) = meta.get(&self.key).and_then(|v| v.get("header")).cloned()
                    && let Some(pending) = self.tools.tools.get_mut(&key)
                {
                    let inner = pending
                        .provider_metadata
                        .get_or_insert_with(Object::new)
                        .entry(self.key.clone())
                        .or_insert_with(|| json!({}));
                    if let Some(record) = inner.as_object_mut() {
                        record.insert("header".into(), header);
                    }
                }
                match input {
                    None => self.tools.finish(key, &mut finished)?,
                    Some(args) => self.tools.finish_with_input(key, &args, &mut finished)?,
                };
                let mut result_events = vec![];
                if !registered && !finished.is_empty() {
                    result_events.push(LLMEvent::ToolInputStart {
                        id: call_id.into(),
                        name: name.into(),
                        namespace: item
                            .get("namespace")
                            .and_then(Value::as_str)
                            .map(String::from),
                        provider_executed: None,
                        provider_metadata: Some(meta),
                    });
                }
                result_events.extend(finished);
                if !result_events.is_empty() {
                    self.lifecycle.step_start(events);
                }
                if result_events.iter().any(|e| {
                    matches!(
                        e,
                        LLMEvent::ToolCall { .. } | LLMEvent::ToolInputError { .. }
                    )
                }) {
                    self.has_function_call = true;
                }
                events.extend(result_events);
            }
            Some("reasoning") => {
                let encrypted = item.get("encrypted_content").cloned();
                let meta = self.reasoning_meta(&id, encrypted.as_ref());
                let summary: Vec<Option<String>> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|p| {
                                if p.get("type").and_then(Value::as_str) == Some("summary_text") {
                                    p.get("text").and_then(Value::as_str).map(String::from)
                                } else {
                                    None
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let content: Vec<Option<String>> = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter(|p| {
                                p.get("type").and_then(Value::as_str) == Some("reasoning_text")
                            })
                            .filter_map(|p| {
                                p.get("text")
                                    .and_then(Value::as_str)
                                    .map(|s| Some(s.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let join = |parts: &[Option<String>]| -> Option<String> {
                    if !parts
                        .iter()
                        .any(|p| p.as_ref().map(|s| !s.is_empty()).unwrap_or(false))
                    {
                        return None;
                    }
                    Some(
                        parts
                            .iter()
                            .flatten()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("\n\n"),
                    )
                };
                let item_text = join(&summary).or_else(|| join(&content));
                if let Some(reasoning_item) = self.reasoning_items.shift_remove(&id) {
                    let count = reasoning_item.parts.len();
                    for (index, status) in &reasoning_item.parts {
                        if *status == PartStatus::Concluded {
                            continue;
                        }
                        let final_text = if count == 1 {
                            item_text.clone()
                        } else {
                            summary.get(*index as usize).cloned().flatten()
                        };
                        self.lifecycle.reasoning_end(
                            events,
                            &format!("{id}:{index}"),
                            Some(meta.clone()),
                            final_text.filter(|t| !t.is_empty()),
                        );
                    }
                    return Ok(());
                }
                self.lifecycle.step_start(events);
                events.push(LLMEvent::ReasoningStart {
                    id: id.clone(),
                    provider_metadata: Some(meta.clone()),
                });
                events.push(LLMEvent::ReasoningEnd {
                    id,
                    text: item_text,
                    provider_metadata: Some(meta),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn map_finish(&self, event: &Value) -> FinishReason {
        let reason = event
            .get("response")
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        match reason {
            None => {
                if self.has_function_call {
                    FinishReason::ToolCalls
                } else if event.get("type").and_then(Value::as_str) == Some("response.incomplete") {
                    FinishReason::Unknown
                } else {
                    FinishReason::Stop
                }
            }
            Some("max_output_tokens") => FinishReason::Length,
            Some("content_filter") => FinishReason::ContentFilter,
            Some(_) => {
                if self.has_function_call {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Unknown
                }
            }
        }
    }

    fn on_response_finish(
        &mut self,
        event: &Value,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        if event.get("type").and_then(Value::as_str) == Some("response.completed") {
            let output = event
                .get("response")
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (index, raw) in output.iter().enumerate() {
                let item = self.resolve_item(raw, Some(index as i64));
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "compaction"
                    && self.lifecycle.step_started
                    && !self.completed_compactions.contains(&id)
                {
                    return Err(self.err(
                        "Cannot recover a compaction checkpoint after output has been emitted",
                    ));
                }
                let recoverable = kind == "compaction"
                    || ((kind == "function_call" || kind == "custom_tool_call")
                        && self.tools.contains(&StreamKey::Id(id)));
                if recoverable {
                    self.on_output_item_done(&item, events)?;
                }
            }
            let mut pending = vec![];
            self.tools.finish_all(&mut pending)?;
            if pending.iter().any(|e| {
                matches!(
                    e,
                    LLMEvent::ToolCall { .. } | LLMEvent::ToolInputError { .. }
                )
            }) {
                self.has_function_call = true;
            }
            events.extend(pending);
        }
        let response = event.get("response");
        let raw = response
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str)
            .map(String::from);
        // Copilot reports its billing on the terminal event, beside `response`.
        let usage = map_usage_in(
            response.and_then(|r| r.get("usage")),
            &self.key,
            &[event, response.unwrap_or(&Value::Null)],
        );
        let rid = response
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let tier = response
            .and_then(|r| r.get("service_tier"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let metadata = if rid.is_some() || tier.is_some() {
            let mut o = Object::new();
            if let Some(r) = response.and_then(|r| r.get("id")) {
                o.insert("responseId".into(), r.clone());
            }
            if let Some(t) = response.and_then(|r| r.get("service_tier")) {
                o.insert("serviceTier".into(), t.clone());
            }
            Some(self.pm(Value::Object(o)))
        } else {
            None
        };
        let mut reason = FinishReasonDetails::raw(self.map_finish(event), raw);
        if reason.normalized == FinishReason::ContentFilter {
            reason.category =
                content_filter_category(response.and_then(|r| r.get("content_filters")));
        }
        self.lifecycle.finish(events, reason, usage, metadata);
        Ok(())
    }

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
