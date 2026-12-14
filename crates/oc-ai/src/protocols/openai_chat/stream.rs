//! Streaming response parsing: usage and finish-reason mapping, reasoning-detail merging and [`ChatParser`].

use super::ADAPTER;
use super::lower::known_details;
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode};
use crate::protocols::lifecycle::Lifecycle;
use crate::protocols::openai_freeform as freeform;
use crate::protocols::openai_freeform::Custom;
use crate::protocols::tool_stream::{StreamKey, ToolStream};
use crate::protocols::{Step, StreamParser, decode_json_frame, route_label, shared};
use crate::route::framing::Frame;
use crate::types::{
    FinishReason, FinishReasonDetails, LLMEvent, LLMRequest, ProviderMetadata, Usage,
};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default)]
struct PendingDelta {
    id: Option<String>,
    name: Option<String>,
    input: String,
    extra: Option<Value>,
}

/// Hooks for wrapper parsers (Venice).
pub trait ChatStreamHooks: Send {
    /// Rewrite the scalar reasoning delta text before emission (`None` hides it).
    fn reasoning_text(&mut self, _field: &str, text: &str) -> Option<String> {
        Some(text.to_string())
    }
    /// Extra provider metadata merged into reasoning-end.
    fn reasoning_end_metadata(&mut self) -> Option<Object> {
        None
    }
}

struct NoHooks;
impl ChatStreamHooks for NoHooks {}

pub struct ChatParser {
    key: String,
    label: String,
    tools: ToolStream,
    custom: IndexMap<String, Custom>,
    /// Stream indexes of custom tool calls, whose JSON fragment closes when the call finishes.
    custom_calls: IndexSet<i64>,
    pending: BTreeMap<i64, PendingDelta>,
    tool_call_events: Vec<LLMEvent>,
    usage: Option<Usage>,
    finish: Option<FinishReasonDetails>,
    lifecycle: Lifecycle,
    reasoning_field: Option<String>,
    reasoning_text_observed: bool,
    details: Vec<Value>,
    details_observed: bool,
    /// Latest `reasoning_opaque` (GitHub Copilot); interleaved reasoning sends a new one before each tool call.
    reasoning_opaque: Option<String>,
    reasoning_emitted: bool,
    latest_tool_index: Option<i64>,
    next_tool_index: i64,
    require_finish_reason: bool,
    pub hooks: Box<dyn ChatStreamHooks>,
    pub error_issue_suffix: bool,
}

pub fn map_usage(usage: &Value, key: &str) -> Option<Usage> {
    map_usage_in(usage, key, &Value::Null)
}

/// `map_usage` for the usage that `frame` carries; the frame may also carry GitHub Copilot's billing.
pub fn map_usage_in(usage: &Value, key: &str, frame: &Value) -> Option<Usage> {
    if !usage.is_object() {
        return None;
    }
    let u = |path: &[&str]| {
        crate::json::path(usage, path)
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
    };
    let input = u(&["prompt_tokens"]);
    let completion = u(&["completion_tokens"]);
    let cached = u(&["prompt_tokens_details", "cached_tokens"])
        .or_else(|| u(&["prompt_cache_hit_tokens"]))
        .or_else(|| u(&["cached_tokens"]))
        .or_else(|| u(&["cache_read_input_tokens"]));
    let write = u(&["prompt_tokens_details", "cache_write_tokens"])
        .or_else(|| u(&["cache_created_input_tokens"]));
    // GitHub Copilot reports reasoning at the top level instead of in `completion_tokens_details`.
    let reasoning =
        u(&["completion_tokens_details", "reasoning_tokens"]).or_else(|| u(&["reasoning_tokens"]));
    // Copilot's Gemini counts reasoning beside `completion_tokens` rather than inside it; the total tells which.
    let output = match (completion, reasoning) {
        (Some(c), Some(r))
            if u(&["total_tokens"]).is_some()
                && u(&["total_tokens"]) == shared::sum_tokens(&[input, Some(c), Some(r)]) =>
        {
            Some(c + r)
        }
        _ => completion,
    };
    let non_cached = shared::subtract_tokens(input, shared::sum_tokens(&[cached, write]));
    let mut pm = Object::new();
    pm.insert(key.into(), usage.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: write,
        reasoning_tokens: reasoning,
        total_tokens: shared::total_tokens(input, output, u(&["total_tokens"])),
        cost: shared::reported_billing(usage, &[frame]),
        provider_metadata: Some(pm),
    })
}

fn map_finish_reason(event: &Value, reason: &str) -> Result<FinishReason, AIError> {
    Ok(match reason {
        "error" => {
            return Err(AIError::unknown_provider(
                "Provider reported an error (finish_reason: error)",
            )
            .with_body(encode(event)));
        }
        "network_error" => {
            return Err(AIError::provider_internal(
                "Provider reported a network error (finish_reason: network_error)",
            )
            .with_body(encode(event)));
        }
        "stop" | "end" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        "function_call" | "tool_calls" => FinishReason::ToolCalls,
        _ => FinishReason::Unknown,
    })
}

fn detail_text(details: &[Value], hide_kimi: bool) -> Option<String> {
    let parts: Vec<String> = details
        .iter()
        .filter_map(|d| {
            let s = |k: &str| {
                d.get(k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            };
            match d.get("type").and_then(Value::as_str) {
                Some("reasoning.text") => s("text"),
                Some("reasoning.summary") => s("summary"),
                Some("summary") if !hide_kimi => s("summary"),
                _ => None,
            }
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.concat())
    }
}

fn conflicting(prev: Option<&Value>, cur: Option<&Value>) -> bool {
    match (prev, cur) {
        (Some(p), Some(c)) if !p.is_null() && !c.is_null() => p != c,
        _ => false,
    }
}

fn truthy_str(v: Option<&Value>) -> bool {
    v.map(crate::json::truthy).unwrap_or(false)
}

fn merge_value(prev: Option<&Value>, cur: Option<&Value>) -> Option<Value> {
    if truthy_str(prev) {
        return prev.cloned();
    }
    if truthy_str(cur) {
        return cur.cloned();
    }
    if prev.is_some() {
        prev.cloned()
    } else {
        cur.cloned()
    }
}

fn merge_details(prev: &Value, detail: &Value) -> Option<Value> {
    let g = |v: &Value, k: &str| v.get(k).cloned();
    if conflicting(prev.get("id"), detail.get("id"))
        || conflicting(prev.get("index"), detail.get("index"))
        || conflicting(prev.get("format"), detail.get("format"))
        || (truthy_str(prev.get("signature"))
            && truthy_str(detail.get("signature"))
            && prev.get("signature") != detail.get("signature"))
    {
        return None;
    }
    let pt = prev.get("type").and_then(Value::as_str);
    let dt = detail.get("type").and_then(Value::as_str);
    let spread = |field: &str| -> Value {
        let mut out = prev.as_object().cloned().unwrap_or_default();
        for (k, v) in detail.as_object().cloned().unwrap_or_default() {
            out.insert(k, v);
        }
        let joined = format!(
            "{}{}",
            prev.get(field).and_then(Value::as_str).unwrap_or(""),
            detail.get(field).and_then(Value::as_str).unwrap_or("")
        );
        out.insert(field.into(), json!(joined));
        Value::Object(out)
    };
    match (pt, dt) {
        (Some("reasoning.text"), Some("reasoning.text"))
        | (Some("reasoning.summary"), Some("reasoning.summary")) => {
            let field = if pt == Some("reasoning.text") {
                "text"
            } else {
                "summary"
            };
            let mut out = spread(field);
            let o = out.as_object_mut().expect("spread() returns an object");
            if let Some(sig) = merge_value(
                g(prev, "signature").as_ref(),
                g(detail, "signature").as_ref(),
            ) {
                o.insert("signature".into(), sig);
            }
            if let Some(fmt) = merge_value(g(prev, "format").as_ref(), g(detail, "format").as_ref())
            {
                o.insert("format".into(), fmt);
            }
            Some(out)
        }
        (Some("summary"), Some("summary")) => Some(spread("summary")),
        _ => None,
    }
}

fn append_details(result: &mut Vec<Value>, details: Vec<Value>) {
    for detail in details {
        let merged = result.last().and_then(|p| merge_details(p, &detail));
        match merged {
            Some(m) => *result.last_mut().expect("merged came from result.last()") = m,
            None => result.push(detail),
        }
    }
}

impl ChatParser {
    pub fn new(request: &LLMRequest) -> Self {
        let compat = request.compat();
        Self {
            key: request.metadata_key(),
            label: route_label(request),
            tools: ToolStream::new(ADAPTER),
            custom: freeform::tools(request),
            custom_calls: IndexSet::new(),
            pending: BTreeMap::new(),
            tool_call_events: vec![],
            usage: None,
            finish: None,
            lifecycle: Lifecycle::new(),
            reasoning_field: compat.reasoning_field.clone(),
            reasoning_text_observed: false,
            details: vec![],
            details_observed: false,
            reasoning_opaque: None,
            reasoning_emitted: false,
            latest_tool_index: None,
            next_tool_index: 0,
            require_finish_reason: compat.require_finish_reason.unwrap_or(true),
            hooks: Box::new(NoHooks),
            error_issue_suffix: false,
        }
    }

    pub fn with_hooks(mut self, hooks: Box<dyn ChatStreamHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    fn reasoning_metadata(
        &self,
        field: Option<&str>,
        details: Option<Vec<Value>>,
    ) -> ProviderMetadata {
        self.reasoning_metadata_with(field, details, None)
    }

    fn reasoning_metadata_with(
        &self,
        field: Option<&str>,
        details: Option<Vec<Value>>,
        opaque: Option<&str>,
    ) -> ProviderMetadata {
        let mut inner = Object::new();
        if let Some(f) = field {
            inner.insert("reasoningField".into(), json!(f));
        }
        if let Some(d) = details {
            inner.insert("reasoningDetails".into(), Value::Array(d));
        }
        if let Some(o) = opaque.filter(|o| !o.is_empty()) {
            inner.insert("reasoningOpaque".into(), json!(o));
        }
        let mut pm = Object::new();
        pm.insert(self.key.clone(), Value::Object(inner));
        pm
    }

    fn tool_index_by_id(&self, id: Option<&str>) -> Option<i64> {
        let id = id?;
        let mut keys: BTreeMap<i64, Option<String>> = BTreeMap::new();
        for (k, p) in &self.pending {
            keys.insert(*k, p.id.clone());
        }
        for (k, t) in &self.tools.tools {
            if let crate::protocols::tool_stream::StreamKey::Index(i) = k {
                keys.insert(*i, Some(t.id.clone()));
            }
        }
        keys.into_iter()
            .find(|(_, v)| v.as_deref() == Some(id))
            .map(|(k, _)| k)
    }

    /// Tool id at `index` (or the latest tool index), from started or pending tools.
    pub fn tool_id(&self, index: Option<i64>) -> Option<String> {
        let index = index.or(self.latest_tool_index)?;
        self.tool_at(index)
            .map(|t| t.id.clone())
            .or_else(|| self.pending.get(&index).and_then(|p| p.id.clone()))
    }

    fn tool_at(&self, index: i64) -> Option<&crate::protocols::tool_stream::PendingTool> {
        self.tools.get(&index.into())
    }

    pub fn handle(&mut self, event: &Value) -> Result<Vec<LLMEvent>, AIError> {
        if let Some(error) = event.get("error").filter(|e| !e.is_null()) {
            return Err(stream_error(event, error));
        }
        let mut events = vec![];
        let choice = event
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first());
        let usage = event
            .get("usage")
            .filter(|u| u.is_object())
            .and_then(|u| map_usage_in(u, &self.key, event))
            .or_else(|| {
                choice
                    .and_then(|c| c.get("usage"))
                    .filter(|u| u.is_object())
                    .and_then(|u| map_usage_in(u, &self.key, event))
            })
            .or_else(|| self.usage.clone());
        let raw_finish = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let finish = match raw_finish {
            Some(raw) => Some(finish_details(event, choice, raw)?),
            None => self.finish.clone(),
        };
        let delta = choice
            .and_then(|c| c.get("delta"))
            .filter(|d| d.is_object());
        let dstr = |k: &str| {
            delta
                .and_then(|d| d.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let tool_deltas: Vec<Value> = delta
            .and_then(|d| d.get("tool_calls"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let reasoning = self.reasoning_candidate(&dstr);
        let detail_array = delta
            .and_then(|d| d.get("reasoning_details"))
            .and_then(Value::as_array);
        // Text, refusal and reasoning that trail the finish reason keep streaming; only tool calls end it.
        let late_tool = tool_deltas.iter().any(|t| {
            crate::json::truthy(t.get("id").unwrap_or(&Value::Null))
                || t.get("function")
                    .map(|f| truthy_str(f.get("name")) || truthy_str(f.get("arguments")))
                    .unwrap_or(false)
                || t.get("custom")
                    .map(|c| truthy_str(c.get("input")))
                    .unwrap_or(false)
        });
        if self.finish.is_some() && late_tool {
            return Err(AIError::invalid_output(
                ADAPTER,
                "OpenAI Chat received content after the finish reason",
            )
            .with_body(encode(event)));
        }
        let first_finish = self.finish.is_none();
        if self.reasoning_field.is_none() {
            self.reasoning_field = reasoning.as_ref().map(|(f, _)| f.clone());
        }
        if reasoning.is_some() {
            self.reasoning_text_observed = true;
        }
        let detail_delta = detail_array.map(|a| known_details(a));
        if let Some(d) = &detail_delta {
            append_details(&mut self.details, d.clone());
            self.details_observed = true;
        }
        if let Some(opaque) = dstr("reasoning_opaque") {
            self.reasoning_opaque = Some(opaque.to_string());
        }
        let delta_metadata = self.reasoning_metadata(self.reasoning_field.clone().as_deref(), None);
        let text = match &detail_delta {
            Some(d) if !d.is_empty() => detail_text(d, self.reasoning_text_observed)
                .or_else(|| reasoning.as_ref().map(|r| r.1.clone())),
            _ => reasoning.as_ref().map(|r| r.1.clone()),
        };
        let text = match (text, &reasoning) {
            (Some(t), Some((field, raw))) if &t == raw => self.hooks.reasoning_text(field, &t),
            (t, _) => t,
        };
        if let Some(t) = text.filter(|t| !t.is_empty()) {
            self.lifecycle.reasoning_delta(
                &mut events,
                "reasoning-0",
                &t,
                Some(delta_metadata.clone()),
            );
        } else if (self.details_observed || self.reasoning_opaque.is_some())
            && !self.lifecycle.is_reasoning_open("reasoning-0")
            && (dstr("content").is_some() || dstr("refusal").is_some() || !tool_deltas.is_empty())
        {
            self.lifecycle.reasoning_start(
                &mut events,
                "reasoning-0",
                Some(delta_metadata.clone()),
            );
        }
        if self.lifecycle.is_reasoning_open("reasoning-0") {
            self.reasoning_emitted = true;
        }
        if let Some(c) = dstr("content") {
            self.lifecycle.text_delta(&mut events, "text-0", c, None);
        }
        if let Some(r) = dstr("refusal") {
            self.lifecycle.text_delta(&mut events, "text-0", r, None);
        }
        let count = tool_deltas.len();
        for (position, tool) in tool_deltas.iter().enumerate() {
            self.apply_tool_delta(position, count, tool, event, &mut events)?;
        }
        let incomplete = matches!(
            finish.as_ref().map(|f| f.normalized),
            Some(FinishReason::ContentFilter | FinishReason::Length)
        );
        if finish.is_some() && !incomplete && first_finish && !self.pending.is_empty() {
            return Err(AIError::invalid_output(
                ADAPTER,
                "OpenAI Chat tool call delta is missing id or name",
            )
            .with_body(encode(event)));
        }
        if finish.is_some() && !incomplete && first_finish && !self.tools.is_empty() {
            self.tool_call_events = self.finish_tools()?;
        }
        self.usage = usage;
        // The first finish reason sticks.
        if first_finish {
            self.finish = finish;
        }
        Ok(events)
    }

    /// The first reasoning field (the one seen before, else the known names) the delta carries, with its text.
    fn reasoning_candidate<'a>(
        &self,
        dstr: &dyn Fn(&str) -> Option<&'a str>,
    ) -> Option<(String, String)> {
        let mut fields: Vec<String> = vec![];
        for f in [
            self.reasoning_field.clone(),
            Some("reasoning_content".into()),
            Some("reasoning".into()),
            Some("reasoning_text".into()),
        ]
        .into_iter()
        .flatten()
        {
            if !fields.contains(&f) {
                fields.push(f);
            }
        }
        fields
            .into_iter()
            .find_map(|f| dstr(&f).map(|t| (f.clone(), t.to_string())))
    }

    /// Applies one streamed `tool_calls` delta: starts, appends to or parks (until id and name are known) a call.
    fn apply_tool_delta(
        &mut self,
        position: usize,
        count: usize,
        tool: &Value,
        event: &Value,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        let tid = tool
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let matched = self.tool_index_by_id(tid);
        let fallback = if count > 1 {
            position as i64
        } else {
            self.latest_tool_index.unwrap_or(position as i64)
        };
        let fallback_id = self
            .tool_at(fallback)
            .map(|t| t.id.clone())
            .or_else(|| self.pending.get(&fallback).and_then(|p| p.id.clone()));
        let index = tool
            .get("index")
            .and_then(Value::as_i64)
            .or(matched)
            .unwrap_or_else(|| match (tid, &fallback_id) {
                (Some(id), Some(fid)) if !fid.is_empty() && fid != id => self.next_tool_index,
                _ => fallback,
            });
        let current = self.tool_at(index).cloned();
        let pending = self.pending.get(&index).cloned();
        let custom = tool.get("custom").filter(|c| c.is_object());
        let fname = tool
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                custom
                    .and_then(|c| c.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        let fargs = tool
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let id = current
            .as_ref()
            .map(|c| c.id.clone())
            .or_else(|| pending.as_ref().and_then(|p| p.id.clone()))
            .or(tid.map(String::from));
        let name = current
            .as_ref()
            .map(|c| c.name.clone())
            .or_else(|| pending.as_ref().and_then(|p| p.name.clone()))
            .or(fname.map(String::from));
        // Custom calls stream raw text; re-encode it as JSON arguments for the call's field.
        let fragment = match custom {
            Some(c) => {
                let raw = c.get("input").and_then(Value::as_str).unwrap_or("");
                if self.custom_calls.insert(index) {
                    freeform::stream_start(self.custom.get(name.as_deref().unwrap_or("")), raw)
                } else {
                    freeform::stream_delta(raw)
                }
            }
            None => fargs.to_string(),
        };
        let text = format!(
            "{}{}",
            pending.as_ref().map(|p| p.input.as_str()).unwrap_or(""),
            fragment
        );
        let extra = pending.as_ref().and_then(|p| p.extra.clone()).or_else(|| {
            let sig = tool
                .get("extra_content")
                .and_then(|e| e.get("google"))
                .and_then(|g| g.get("thought_signature"))
                .and_then(Value::as_str)?;
            Some(json!({"google": {"thought_signature": sig}}))
        });
        self.latest_tool_index = Some(index);
        self.next_tool_index = self.next_tool_index.max(index + 1);
        let id = id.filter(|s| !s.is_empty());
        let name = name.filter(|s| !s.is_empty());
        if current.is_none() && (id.is_none() || name.is_none()) {
            self.pending.insert(
                index,
                PendingDelta {
                    id,
                    name,
                    input: text,
                    extra,
                },
            );
            return Ok(());
        }
        if pending.is_some() {
            self.pending.remove(&index);
        }
        let pm = extra.map(|e| {
            let mut inner = Object::new();
            inner.insert("extraContent".into(), e);
            let mut pm = Object::new();
            pm.insert(self.key.clone(), Value::Object(inner));
            pm
        });
        let mut out = vec![];
        self.tools
            .append_or_start(
                index,
                id.as_deref(),
                name.as_deref(),
                &text,
                pm,
                "OpenAI Chat tool call delta is missing id or name",
                &mut out,
            )
            .map_err(|e| e.with_body(encode(event)))?;
        if !out.is_empty() {
            self.lifecycle.step_start(events);
        }
        events.extend(out);
        Ok(())
    }

    /// Custom calls close their JSON fragment before every pending call finishes.
    fn finish_tools(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        let mut out = vec![];
        let keys: Vec<StreamKey> = self
            .custom_calls
            .iter()
            .map(|i| StreamKey::Index(*i))
            .collect();
        freeform::close(&mut self.tools, &keys, None, &mut out);
        freeform::settle(&mut self.tools, &keys, &self.custom, &self.key);
        self.tools.finish_all(&mut out)?;
        Ok(out)
    }

    pub fn finish_events(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        if self.finish.is_none() && self.require_finish_reason {
            return Err(AIError::incomplete_stream(
                ADAPTER,
                "OpenAI Chat stream ended without finish_reason",
            ));
        }
        let mut events = vec![];
        let tool_call_events = if self.finish.is_none() && !self.tools.is_empty() {
            self.finish_tools()?
        } else {
            std::mem::take(&mut self.tool_call_events)
        };
        let has_tool_calls = !tool_call_events.is_empty();
        let reason = match &self.finish {
            Some(f) => {
                let mut f = f.clone();
                if f.normalized == FinishReason::Stop && has_tool_calls {
                    f.normalized = FinishReason::ToolCalls;
                }
                f
            }
            None => FinishReasonDetails::new(if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }),
        };
        let mut metadata = self.reasoning_metadata_with(
            self.reasoning_field.clone().as_deref(),
            if self.details_observed {
                Some(self.details.clone())
            } else {
                None
            },
            self.reasoning_opaque.clone().as_deref(),
        );
        if let Some(extra) = self.hooks.reasoning_end_metadata()
            && let Some(inner) = metadata.get_mut(&self.key).and_then(Value::as_object_mut)
        {
            for (k, v) in extra {
                inner.insert(k, v);
            }
        }
        if (self.details_observed || self.reasoning_opaque.is_some()) && !self.reasoning_emitted {
            let m = self.reasoning_metadata(self.reasoning_field.clone().as_deref(), None);
            self.lifecycle
                .reasoning_start(&mut events, "reasoning-0", Some(m));
        }
        self.lifecycle
            .reasoning_end(&mut events, "reasoning-0", Some(metadata), None);
        if has_tool_calls {
            self.lifecycle.step_start(&mut events);
        }
        events.extend(tool_call_events);
        self.lifecycle
            .finish(&mut events, reason, self.usage.clone(), None);
        Ok(events)
    }
}

impl StreamParser for ChatParser {
    fn step(&mut self, frame: &Frame) -> Result<Step, AIError> {
        if let Frame::Text(t) = frame
            && t == "[DONE]"
        {
            return Ok(Step::terminal(vec![]));
        }
        let event = decode_json_frame(ADAPTER, &self.label, frame)?;
        if !event.is_object() {
            return Err(AIError::invalid_output(
                ADAPTER,
                format!("Invalid {} stream event", self.label),
            )
            .with_body(encode(&event)));
        }
        Ok(Step::events(self.handle(&event)?))
    }
    fn on_halt(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        self.finish_events()
    }
}

/// A provider error object inside a stream chunk.
fn stream_error(event: &Value, error: &Value) -> AIError {
    let message = match error {
        Value::String(s) => s.clone(),
        other => other
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    let status = error.get("code").and_then(Value::as_u64).map(|c| c as u16);
    classify_provider_failure(ProviderFailure {
        message,
        status,
        raw_body: Some(encode(event)),
        ..Default::default()
    })
}

/// The finish details of a chunk whose choice carries `raw` as its finish reason.
fn finish_details(
    event: &Value,
    choice: Option<&Value>,
    raw: &str,
) -> Result<FinishReasonDetails, AIError> {
    let mut details = FinishReasonDetails::raw(
        map_finish_reason(event, raw)?,
        Some(
            choice
                .and_then(|c| c.get("native_finish_reason"))
                .and_then(Value::as_str)
                .unwrap_or(raw)
                .to_string(),
        ),
    );
    if raw == "content_filter" {
        details.category = shared::content_filter_category(&[
            choice
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("copilot_annotations")),
            choice.and_then(|c| c.get("content_filter_results")),
        ]);
    }
    Ok(details)
}
