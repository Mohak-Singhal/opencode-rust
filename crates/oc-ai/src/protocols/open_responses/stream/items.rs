//! [`ResponsesParser`] handling of output items: added, streamed arguments, hosted tools and done.

use super::{PartStatus, ReasoningItem, ResponsesParser, raw_input};
use crate::error::AIError;
use crate::json::Object;
use crate::protocols::open_responses::lower::message_phase;
use crate::protocols::openai_freeform as freeform;
use crate::protocols::tool_stream::{PendingTool, StreamKey};
use crate::types::{CompactionPart, LLMEvent, ToolResultValue};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

impl ResponsesParser {
    pub(super) fn on_output_item_added(&mut self, item: &Value, events: &mut Vec<LLMEvent>) {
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

    pub(super) fn on_summary_part_done(&mut self, item_id: &str, index: i64) {
        if let Some(item) = self.reasoning_items.get_mut(item_id)
            && item.parts.get(&index) == Some(&PartStatus::Active)
        {
            item.parts.insert(index, PartStatus::CanConclude);
        }
    }

    pub(super) fn on_arguments(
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

    pub(super) fn hosted_done(
        &mut self,
        item: &Value,
        events: &mut Vec<LLMEvent>,
    ) -> Result<bool, AIError> {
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

    pub(super) fn on_output_item_done(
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
}
