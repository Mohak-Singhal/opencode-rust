//! `ChatParser` event handling (split from `stream` for size): chunk
//! dispatch, reasoning candidates, and tool-call delta application.

use serde_json::{Value, json};

use crate::error::AIError;
use crate::json::{Object, encode};
use crate::protocols::openai_freeform as freeform;
use crate::types::{FinishReason, LLMEvent};

use super::super::ADAPTER;
use super::super::lower::known_details;
use super::{
    ChatParser, PendingDelta, append_details, detail_text, finish_details, map_usage_in,
    stream_error, truthy_str,
};

impl ChatParser {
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
}
