//! Reduction of child session events into frames and blockers.

use super::{Child, FALLBACK_LABEL, SubagentTracker, s, source_key, text};
use crate::api::types::{Event, FormInfo, PermissionRequest};
use crate::mini::transport::fragment_ref;
use crate::mini::types::{
    EntryKind, MiniForm, MiniPermission, Phase, Source, StreamCommit, SubagentStatus, ToolPart,
    ToolStatus,
};
use serde_json::Value;

impl SubagentTracker {
    pub(super) fn reduce(&mut self, sid: &str, event: &Event) {
        let thinking = self.thinking;
        let directory = self.directory.clone();
        let directory = directory.as_deref();
        let data = &event.data;
        let am = s(data, "assistantMessageID").to_string();
        let kind = event.kind.as_str();
        let mut emit = false;
        let mut detail = false;
        {
            let Some(child) = self.children.get_mut(sid) else {
                return;
            };
            match kind {
                "session.inbox.enqueued" => {
                    if s(data.get("item").unwrap_or(&Value::Null), "type") == "user" {
                        child
                            .prompts
                            .insert(s(data, "inboxID").into(), data["item"]["payload"].clone());
                    }
                }
                "session.inbox.delivered" => {
                    let id = s(data, "inboxID").to_string();
                    if let Some(p) = child.prompts.remove(&id)
                        && Self::user_frame(child, &id, &p)
                    {
                        Self::touch(child, event.created);
                        detail = true;
                    }
                }
                "session.inbox.cancelled" => {
                    child.prompts.remove(s(data, "inboxID"));
                }
                "session.step.started" => {
                    Self::touch(child, event.created);
                    if child.label == FALLBACK_LABEL
                        && let Some(a) = text(data.get("agent"))
                    {
                        child.label = crate::util::locale::titlecase(&a);
                    }
                    child.status = SubagentStatus::Running;
                    emit = true;
                }
                "session.text.delta" | "session.text.ended" => {
                    detail = Self::reduce_text(child, event, &am);
                }
                "session.reasoning.delta" | "session.reasoning.ended" => {
                    detail = Self::reduce_reasoning(child, event, &am, thinking);
                }
                "session.tool.input.started" => {
                    Self::reduce_tool_input_started(child, event, &am, directory);
                }
                "session.tool.input.delta" | "session.tool.input.ended" => {
                    Self::reduce_tool_input(child, event, &am, directory);
                }
                "session.tool.called"
                | "session.tool.progress"
                | "session.tool.success"
                | "session.tool.failed" => {
                    detail = Self::reduce_tool_state(child, event, &am, directory);
                }
                "permission.asked" => {
                    Self::reduce_permission_asked(child, data);
                    emit = true;
                }
                "permission.replied" => {
                    let id = s(data, "requestID").to_string();
                    child.permissions.retain(|p| p.request.id != id);
                    emit = true;
                }
                "form.created" => {
                    if let Ok(form) = serde_json::from_value::<FormInfo>(
                        data.get("form").cloned().unwrap_or(Value::Null),
                    ) && !child.forms.iter().any(|f| f.form.id == form.id)
                    {
                        child.forms.push(MiniForm {
                            form,
                            location: None,
                        });
                    }
                    emit = true;
                }
                "form.replied" | "form.cancelled" => {
                    let id = s(data, "id").to_string();
                    child.forms.retain(|f| f.form.id != id);
                    emit = true;
                }
                "session.step.failed" => {
                    Self::set_frame(
                        child,
                        format!("error:{am}"),
                        StreamCommit {
                            kind: EntryKind::Error,
                            source: Source::System,
                            text: s(&data["error"], "message").into(),
                            phase: Phase::Start,
                            message_id: Some(am.clone()),
                            ..Default::default()
                        },
                    );
                    Self::touch(child, event.created);
                    detail = true;
                }
                "session.execution.started" => {
                    child.status = SubagentStatus::Running;
                    Self::touch(child, event.created);
                    emit = true;
                }
                "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted" => {
                    child.status = match kind {
                        "session.execution.succeeded" => SubagentStatus::Completed,
                        "session.execution.interrupted" => SubagentStatus::Cancelled,
                        _ => SubagentStatus::Error,
                    };
                    Self::touch(child, event.created);
                    emit = true;
                }
                _ => {}
            }
        }
        if emit {
            self.emit();
        }
        if detail {
            self.notify_detail(sid);
        }
    }

    /// `session.text.delta`/`ended`; returns whether the child's detail view changed.
    fn reduce_text(child: &mut Child, event: &Event, am: &str) -> bool {
        let (data, kind) = (&event.data, event.kind.as_str());
        let (m, p) = fragment_ref(
            am,
            "text",
            data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
        );
        let update = if kind == "session.text.delta" {
            child.fragments.delta(&m, &p, s(data, "delta"))
        } else {
            Some(child.fragments.end(&m, &p, s(data, "text")))
        };
        let Some(update) = update else { return false };
        let t = if kind == "session.text.delta" {
            update.text.clone()
        } else {
            s(data, "text").to_string()
        };
        Self::set_frame(
            child,
            update.key.clone(),
            StreamCommit {
                kind: EntryKind::Assistant,
                source: Source::Assistant,
                text: t,
                phase: Phase::Progress,
                message_id: Some(am.to_string()),
                part_id: Some(update.part_id.clone()),
                ..Default::default()
            },
        );
        Self::touch(child, event.created);
        true
    }

    /// `session.reasoning.delta`/`ended`; returns whether the child's detail view changed.
    fn reduce_reasoning(child: &mut Child, event: &Event, am: &str, thinking: bool) -> bool {
        let (data, kind) = (&event.data, event.kind.as_str());
        let (m, p) = fragment_ref(
            am,
            "reasoning",
            data.get("ordinal").and_then(|o| o.as_i64()).unwrap_or(0),
        );
        let update = if kind == "session.reasoning.delta" {
            child.fragments.delta(&m, &p, s(data, "delta"))
        } else {
            Some(child.fragments.end(&m, &p, s(data, "text")))
        };
        let Some(update) = update else { return false };
        if !thinking {
            return false;
        }
        let t = if kind == "session.reasoning.delta" {
            update.text.clone()
        } else {
            s(data, "text").to_string()
        };
        Self::set_frame(
            child,
            update.key.clone(),
            StreamCommit {
                kind: EntryKind::Reasoning,
                source: Source::Reasoning,
                text: format!("Thinking: {t}"),
                phase: Phase::Progress,
                message_id: Some(am.to_string()),
                part_id: Some(update.part_id.clone()),
                ..Default::default()
            },
        );
        true
    }

    fn reduce_tool_input_started(
        child: &mut Child,
        event: &Event,
        am: &str,
        directory: Option<&str>,
    ) {
        let data = &event.data;
        if child
            .finished_tools
            .contains(&source_key(am, s(data, "id")))
        {
            return;
        }
        let part = ToolPart {
            id: s(data, "id").into(),
            name: s(data, "name").into(),
            status: ToolStatus::Streaming,
            input: Value::String(String::new()),
            created: event.created,
            ..Default::default()
        };
        Self::child_tool(child, &part, am, directory);
    }

    /// `session.tool.input.delta`/`ended`: grows the streaming tool's raw input.
    fn reduce_tool_input(child: &mut Child, event: &Event, am: &str, directory: Option<&str>) {
        let (data, kind) = (&event.data, event.kind.as_str());
        let Some(cur) = child.tools.get(&source_key(am, s(data, "id"))).cloned() else {
            return;
        };
        if cur.status != ToolStatus::Streaming {
            return;
        }
        let input = if kind == "session.tool.input.ended" {
            s(data, "text").to_string()
        } else {
            format!(
                "{}{}",
                cur.input.as_str().unwrap_or_default(),
                s(data, "delta")
            )
        };
        Self::child_tool(
            child,
            &ToolPart {
                input: Value::String(input),
                ..cur
            },
            am,
            directory,
        );
    }

    /// `session.tool.called`/`progress`/`success`/`failed`; returns whether the detail view changed.
    fn reduce_tool_state(
        child: &mut Child,
        event: &Event,
        am: &str,
        directory: Option<&str>,
    ) -> bool {
        let k = source_key(am, s(&event.data, "id"));
        if child.finished_tools.contains(&k) {
            return false;
        }
        let cur = child.tools.get(&k).cloned();
        let part = Self::tool_state_part(event, cur.as_ref());
        Self::child_tool(child, &part, am, directory);
        Self::touch(child, event.created);
        true
    }

    /// The tool part after a tool lifecycle event, merged with the current part `cur`.
    fn tool_state_part(event: &Event, cur: Option<&ToolPart>) -> ToolPart {
        let (data, kind) = (&event.data, event.kind.as_str());
        let prior_input = cur
            .filter(|c| c.status != ToolStatus::Streaming)
            .map(|c| c.input.clone())
            .unwrap_or(Value::Object(Default::default()));
        let name = cur.map(|c| c.name.clone()).unwrap_or("tool".into());
        let created = cur.map(|c| c.created).unwrap_or(event.created);
        match kind {
            "session.tool.called" => ToolPart {
                id: s(data, "id").into(),
                name,
                status: ToolStatus::Running,
                input: data
                    .get("input")
                    .cloned()
                    .unwrap_or(Value::Object(Default::default())),
                metadata: Value::Object(Default::default()),
                created,
                ran: Some(event.created),
                executed: data.get("executed").cloned(),
                native: data.get("native").cloned(),
                ..Default::default()
            },
            "session.tool.progress" => ToolPart {
                id: s(data, "id").into(),
                name,
                status: ToolStatus::Running,
                input: prior_input,
                metadata: data
                    .get("metadata")
                    .cloned()
                    .unwrap_or(Value::Object(Default::default())),
                created,
                ran: cur.and_then(|c| c.ran).or(Some(event.created)),
                ..Default::default()
            },
            _ => {
                let failed = kind == "session.tool.failed";
                ToolPart {
                    id: s(data, "id").into(),
                    name,
                    status: if failed {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Completed
                    },
                    input: prior_input,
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
                    created,
                    ran: cur.and_then(|c| c.ran),
                    completed: Some(event.created),
                    ..Default::default()
                }
            }
        }
    }

    fn reduce_permission_asked(child: &mut Child, data: &Value) {
        if let Ok(request) = serde_json::from_value::<PermissionRequest>(data.clone())
            && !child.permissions.iter().any(|p| p.request.id == request.id)
        {
            let tool = super::super::transport::permission_source_key(&request)
                .and_then(|k| child.tool_sources.get(&k).cloned());
            child.permissions.push(MiniPermission { request, tool });
        }
    }
}
