//! Stream (assistant output) and prompt event reduction.

use super::commits::data_str;
use super::fragments::{fragment_ref, key};
use super::{Transport, permission_source_key};
use crate::api::types::{Event, FormInfo, PermissionRequest};
use crate::mini::types::{
    EntryKind, MiniForm, MiniPermission, Phase, Source, StreamCommit, ToolPart, ToolStatus,
};
use crate::store::decode_event;
use serde_json::Value;

impl Transport {
    pub(super) fn apply_stream_event(&mut self, event: &Event) {
        let kind = event.kind.as_str();
        let data = &event.data;
        let am = data_str(data, "assistantMessageID").to_string();
        match event.kind.as_str() {
            "session.text.delta" => {
                let (m, p) = fragment_ref(
                    &am,
                    "text",
                    data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
                );
                let delta = data_str(data, "delta").to_string();
                if self.fragments.delta(&m, &p, &delta).is_none() {
                    return;
                }
                if !self.show_tools() {
                    self.buffer_quiet_text(&am, &p, &delta, false);
                    return;
                }
                self.write(
                    vec![StreamCommit {
                        kind: EntryKind::Assistant,
                        source: Source::Assistant,
                        text: delta,
                        phase: Phase::Progress,
                        message_id: Some(am),
                        part_id: Some(p),
                        ..Default::default()
                    }],
                    None,
                );
            }
            "session.text.ended" => {
                let (m, p) = fragment_ref(
                    &am,
                    "text",
                    data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
                );
                let text = data_str(data, "text").to_string();
                let update = self.fragments.end(&m, &p, &text);
                if !self.show_tools() {
                    self.buffer_quiet_text(&am, &update.part_id, &text, true);
                    return;
                }
                if text.len() > update.previous.len() {
                    self.write(
                        vec![StreamCommit {
                            kind: EntryKind::Assistant,
                            source: Source::Assistant,
                            text: text.get(update.previous.len()..).unwrap_or_default().into(),
                            phase: Phase::Progress,
                            message_id: Some(am),
                            part_id: Some(update.part_id),
                            ..Default::default()
                        }],
                        None,
                    );
                }
            }
            "session.reasoning.delta" => {
                let (m, p) = fragment_ref(
                    &am,
                    "reasoning",
                    data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
                );
                let delta = data_str(data, "delta").to_string();
                let Some(update) = self.fragments.delta(&m, &p, &delta) else {
                    return;
                };
                if self.thinking {
                    let text = if update.previous.is_empty() {
                        format!("Thinking: {delta}")
                    } else {
                        delta
                    };
                    self.write(
                        vec![StreamCommit {
                            kind: EntryKind::Reasoning,
                            source: Source::Reasoning,
                            text,
                            phase: Phase::Progress,
                            message_id: Some(am),
                            part_id: Some(update.part_id),
                            ..Default::default()
                        }],
                        None,
                    );
                }
            }
            "session.reasoning.ended" => {
                let (m, p) = fragment_ref(
                    &am,
                    "reasoning",
                    data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
                );
                let text = data_str(data, "text").to_string();
                let update = self.fragments.end(&m, &p, &text);
                if self.thinking && text.len() > update.previous.len() {
                    let t = if update.previous.is_empty() {
                        format!("Thinking: {text}")
                    } else {
                        text.get(update.previous.len()..)
                            .unwrap_or_default()
                            .to_string()
                    };
                    self.write(
                        vec![StreamCommit {
                            kind: EntryKind::Reasoning,
                            source: Source::Reasoning,
                            text: t,
                            phase: Phase::Progress,
                            message_id: Some(am),
                            part_id: Some(update.part_id),
                            ..Default::default()
                        }],
                        None,
                    );
                }
            }
            "session.tool.input.started" => {
                let part = ToolPart {
                    id: data_str(data, "id").into(),
                    name: data_str(data, "name").into(),
                    status: ToolStatus::Streaming,
                    input: Value::String(String::new()),
                    created: event.created,
                    ..Default::default()
                };
                self.render_tool(&am, &part, true);
            }
            "session.tool.input.delta" | "session.tool.input.ended" => {
                let k = key(&am, data_str(data, "id"));
                let Some(cur) = self.tracks.get(&k).cloned() else {
                    return;
                };
                if cur.part.status != ToolStatus::Streaming {
                    return;
                }
                let input = if kind == "session.tool.input.ended" {
                    data_str(data, "text").to_string()
                } else {
                    format!(
                        "{}{}",
                        cur.part.input.as_str().unwrap_or_default(),
                        data_str(data, "delta")
                    )
                };
                let part = ToolPart {
                    input: Value::String(input),
                    ..cur.part
                };
                self.render_tool(&am, &part, true);
            }
            "session.tool.called" => {
                let k = key(&am, data_str(data, "id"));
                if self.finished_tools.contains(&k) {
                    return;
                }
                let cur = self.tracks.get(&k).map(|t| t.part.clone());
                let part = ToolPart {
                    id: data_str(data, "id").into(),
                    name: cur
                        .as_ref()
                        .map(|c| c.name.clone())
                        .unwrap_or("tool".into()),
                    status: ToolStatus::Running,
                    input: data
                        .get("input")
                        .cloned()
                        .unwrap_or(Value::Object(Default::default())),
                    metadata: Value::Object(Default::default()),
                    content: vec![],
                    error: None,
                    created: cur.as_ref().map(|c| c.created).unwrap_or(event.created),
                    ran: Some(event.created),
                    completed: None,
                    executed: data.get("executed").cloned(),
                    native: data.get("native").cloned(),
                };
                self.render_tool(&am, &part, true);
            }
            "session.tool.progress" => {
                let k = key(&am, data_str(data, "id"));
                if self.finished_tools.contains(&k) {
                    return;
                }
                let cur = self.tracks.get(&k).map(|t| t.part.clone());
                let part = ToolPart {
                    id: data_str(data, "id").into(),
                    name: cur
                        .as_ref()
                        .map(|c| c.name.clone())
                        .unwrap_or("tool".into()),
                    status: ToolStatus::Running,
                    input: cur
                        .as_ref()
                        .filter(|c| c.status != ToolStatus::Streaming)
                        .map(|c| c.input.clone())
                        .unwrap_or(Value::Object(Default::default())),
                    metadata: data
                        .get("metadata")
                        .cloned()
                        .unwrap_or(Value::Object(Default::default())),
                    content: vec![],
                    error: None,
                    created: cur.as_ref().map(|c| c.created).unwrap_or(event.created),
                    ran: cur.as_ref().and_then(|c| c.ran).or(Some(event.created)),
                    completed: None,
                    executed: cur.as_ref().and_then(|c| c.executed.clone()),
                    native: cur.as_ref().and_then(|c| c.native.clone()),
                };
                self.render_tool(&am, &part, true);
            }
            "session.tool.success" | "session.tool.failed" => {
                let k = key(&am, data_str(data, "id"));
                let cur = self.tracks.get(&k).map(|t| t.part.clone());
                let failed = kind == "session.tool.failed";
                let native = match (
                    data.get("native").filter(|n| !n.is_null()),
                    cur.as_ref().and_then(|c| c.native.clone()),
                ) {
                    (Some(n), Some(Value::Object(mut base))) => {
                        if let Some(o) = n.as_object() {
                            for (k, v) in o {
                                base.insert(k.clone(), v.clone());
                            }
                        }
                        Some(Value::Object(base))
                    }
                    (Some(n), _) => Some(n.clone()),
                    (None, c) => c,
                };
                let part = ToolPart {
                    id: data_str(data, "id").into(),
                    name: cur
                        .as_ref()
                        .map(|c| c.name.clone())
                        .unwrap_or("tool".into()),
                    status: if failed {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Completed
                    },
                    input: cur
                        .as_ref()
                        .filter(|c| c.status != ToolStatus::Streaming)
                        .map(|c| c.input.clone())
                        .unwrap_or(Value::Object(Default::default())),
                    metadata: data
                        .get("metadata")
                        .cloned()
                        .unwrap_or(Value::Object(Default::default())),
                    content: data
                        .get("content")
                        .and_then(|c| c.as_array())
                        .cloned()
                        .unwrap_or_default(),
                    error: if failed {
                        data.get("error").cloned()
                    } else {
                        None
                    },
                    created: cur.as_ref().map(|c| c.created).unwrap_or(event.created),
                    ran: cur.as_ref().and_then(|c| c.ran),
                    completed: Some(event.created),
                    executed: data.get("executed").cloned(),
                    native,
                };
                self.render_tool(&am, &part, true);
            }
            _ => {}
        }
    }

    pub(super) fn apply_prompt_event(&mut self, event: &Event) {
        let data = &event.data;
        match event.kind.as_str() {
            "permission.asked" => {
                if let Ok(request) = decode_event::<PermissionRequest>(data)
                    && !self.permissions.iter().any(|p| p.request.id == request.id)
                {
                    let tool = permission_source_key(&request)
                        .and_then(|k| self.tool_sources.get(&k).cloned());
                    self.permissions.push(MiniPermission { request, tool });
                }
                self.sync_blockers();
            }
            "permission.replied" => {
                let id = data_str(data, "requestID").to_string();
                self.permissions.retain(|p| p.request.id != id);
                self.prune_tool_sources();
                self.sync_blockers();
            }
            "form.created" => {
                if let Ok(form) = decode_event::<FormInfo>(data.get("form").unwrap_or(&Value::Null))
                    && !self.forms.iter().any(|f| f.form.id == form.id)
                {
                    self.forms.push(MiniForm {
                        form,
                        location: None,
                    });
                }
                self.sync_blockers();
            }
            "form.replied" | "form.cancelled" => {
                let id = data_str(data, "id").to_string();
                self.forms.retain(|f| f.form.id != id);
                self.sync_blockers();
            }
            _ => {}
        }
    }
}
