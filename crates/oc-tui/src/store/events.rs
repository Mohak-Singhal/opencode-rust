//! Server event projection: the top-level `apply` dispatch.

use super::{Catalog, Effect, Store, decode_event};
use crate::api::types::{
    Content, Event, JobInfo, LocationRef, Message, MessageTime, ModelRef, Retry, SessionError,
    TokenUsage,
};
use serde_json::{Value, json};

impl Store {
    /// Apply one server event. Returns follow-up reads.
    pub fn apply(&mut self, ev: &Event) -> Vec<Effect> {
        self.generation += 1;
        let mut fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match ev.kind.as_str() {
            "server.connected" => {
                fx.push(Effect::ActiveSync);
                fx.push(Effect::LocationSync);
                fx.push(Effect::Catalog(self.directory.clone(), Catalog::Vcs));
                // Synced job trees list again, pruning jobs that settled while away.
                let mut roots: Vec<String> = self.job_tree.keys().cloned().collect();
                roots.sort();
                for root in roots {
                    self.job_invalidate(&root);
                    if self.job_sync_start(&root) {
                        fx.push(Effect::JobSync(root));
                    }
                }
            }
            "experimental.job.updated" => {
                if let Some(info) = d.get("info").and_then(|i| decode_event::<JobInfo>(i).ok()) {
                    self.apply_job(info);
                }
            }
            "session.created" => {
                self.clear_deleted(&sid);
                self.outbox.remove(&sid);
                fx.push(Effect::SessionSync(sid.clone()));
                self.loaded.insert(format!("session.pending:{sid}"));
                self.loaded.insert(format!("session.message:{sid}"));
            }
            "session.deleted" => self.mark_deleted(&sid),
            // Session archiving (2.1): only the archive time changes.
            "session.archived" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.time.archived = Some(ev.created);
                }
            }
            "session.unarchived" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.time.archived = None;
                }
            }
            "session.usage.updated" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.cost = d.get("cost").and_then(|v| v.as_f64()).unwrap_or(info.cost);
                    if let Some(t) = d.get("tokens").and_then(|t| decode_event(t).ok()) {
                        info.tokens = t;
                    }
                }
            }
            "session.agent.selected" => {
                let previous = self.sessions.get(&sid).and_then(|s| s.agent.clone());
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.agent = Some(s("agent"));
                }
                let m = Message {
                    id: ev.message_id(),
                    kind: "agent-switched".into(),
                    agent: Some(s("agent")),
                    previous: previous.map(Value::String),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.model.selected" => {
                let model: Option<ModelRef> = d.get("model").and_then(|m| decode_event(m).ok());
                // The model it switched from: the event's `previous`, else the session's model so far.
                let previous = d
                    .get("previous")
                    .filter(|p| !p.is_null())
                    .cloned()
                    .or_else(|| {
                        self.sessions
                            .get(&sid)
                            .and_then(|s| s.model.as_ref())
                            .map(|m| json!(m))
                    });
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.model = model.clone();
                }
                if !self.messages.contains_key(&sid) {
                    return fx;
                }
                let m = Message {
                    id: ev.message_id(),
                    kind: "model-switched".into(),
                    model,
                    previous,
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
                fx.push(Effect::MessageGet(sid.clone(), ev.message_id()));
            }
            "session.renamed" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.title = Some(s("title"));
                } else {
                    fx.push(Effect::SessionSync(sid.clone()));
                }
            }
            "session.permissions" => {}
            "session.moved" => {
                if let Some(current) = self.sessions.get(&sid).cloned() {
                    let location: LocationRef = d
                        .get("location")
                        .and_then(|l| decode_event(l).ok())
                        .unwrap_or_default();
                    let previous = json!({
                        "location": current.location,
                        "projectID": current.project_id,
                        "subpath": current.subpath,
                    });
                    let info = self.sessions.get_mut(&sid).unwrap();
                    info.location = location.clone();
                    info.project_id = d
                        .get("projectID")
                        .and_then(|p| p.as_str())
                        .unwrap_or("")
                        .to_string();
                    info.subpath = d
                        .get("subpath")
                        .and_then(|p| p.as_str())
                        .map(|s| s.to_string());
                    let m = Message {
                        id: ev.message_id(),
                        kind: "location-switched".into(),
                        location: Some(location),
                        previous: Some(previous),
                        time: MessageTime {
                            created: ev.created,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    self.insert_message(&sid, m);
                }
            }
            kind if kind.starts_with("session.inbox.") => fx.extend(self.apply_inbox_event(ev)),
            "session.instructions.updated" => {
                let Some(text) = d.get("text").and_then(|t| t.as_str()) else {
                    return fx;
                };
                let keys: Vec<String> = d
                    .get("delta")
                    .and_then(|v| v.as_object())
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default();
                let m = Message {
                    id: ev.message_id(),
                    kind: "system".into(),
                    text: Some(text.to_string()),
                    description: Some(format!("Instructions updated: {}", keys.join(", "))),
                    metadata: ev.metadata.clone(),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.synthetic" => {
                let m = Message {
                    id: ev.message_id(),
                    kind: "synthetic".into(),
                    text: Some(s("text")),
                    description: d
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    metadata: d.get("metadata").cloned(),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.skill.activated" => {
                let m = Message {
                    id: ev.message_id(),
                    kind: "skill".into(),
                    skill: Some(s("id")),
                    name: Some(s("name")),
                    text: Some(s("text")),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.shell.started" => {
                let shell = d.get("shell").cloned().unwrap_or(Value::Null);
                let background = shell.pointer("/metadata/background") == Some(&Value::Bool(true));
                let mut metadata = ev.metadata.clone();
                if background {
                    let mut o = metadata
                        .and_then(|m| m.as_object().cloned())
                        .unwrap_or_default();
                    o.insert("background".into(), Value::Bool(true));
                    metadata = Some(Value::Object(o));
                }
                let m = Message {
                    id: ev.message_id(),
                    kind: "shell".into(),
                    shell_id: shell
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    command: shell
                        .get("command")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    status: shell
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    exit: shell.get("exit").and_then(|v| v.as_i64()),
                    metadata,
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.shell.ended" => {
                let shell = d.get("shell").cloned().unwrap_or(Value::Null);
                let shell_id = shell
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(list) = self.messages.get_mut(&sid)
                    && let Some(m) = list
                        .iter_mut()
                        .rev()
                        .find(|m| m.kind == "shell" && m.shell_id.as_deref() == Some(&shell_id))
                {
                    m.status = shell
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    m.exit = shell.get("exit").and_then(|v| v.as_i64());
                    m.output = d.get("output").and_then(|o| decode_event(o).ok());
                    m.time.completed = Some(ev.created);
                    m.touch();
                }
            }
            kind if kind.starts_with("session.step.") => fx.extend(self.apply_step_event(ev)),
            kind if kind.starts_with("session.text.")
                || kind.starts_with("session.tool.")
                || kind.starts_with("session.reasoning.") =>
            {
                fx.extend(self.apply_stream_event(ev))
            }
            "session.retry.scheduled" => {
                let r = Retry {
                    attempt: d.get("attempt").and_then(|v| v.as_i64()).unwrap_or(0),
                    at: d.get("at").and_then(|v| v.as_i64()).unwrap_or(0),
                    error: d
                        .get("error")
                        .and_then(|e| decode_event(e).ok())
                        .unwrap_or_default(),
                };
                self.edit_assistant(&sid, &s("assistantMessageID"), move |m| m.retry = Some(r));
            }
            "session.execution.started" => {
                self.active.insert(sid.clone(), true);
            }
            "session.compaction.started" => {
                let input = d
                    .get("inputID")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(i) = &input {
                    self.remove_pending(&sid, i);
                }
                let m = Message {
                    id: input.unwrap_or_else(|| ev.message_id()),
                    kind: "compaction".into(),
                    status: Some("running".into()),
                    reason: d
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    summary: Some(String::new()),
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                self.active.insert(sid.clone(), false);
                if let Some(list) = self.messages.get_mut(&sid)
                    && let Some(cur) = Self::active_assistant(list)
                {
                    cur.retry = None;
                    cur.touch();
                }
                if ev.kind == "session.execution.interrupted" && s("reason") == "shutdown" {
                    return fx;
                }
                let outcome = match ev.kind.as_str() {
                    "session.execution.succeeded" => "succeeded",
                    "session.execution.failed" => "failed",
                    _ => "interrupted",
                };
                let m = Message {
                    id: ev.message_id(),
                    kind: "idle".into(),
                    outcome: Some(outcome.into()),
                    error: if outcome == "failed" {
                        d.get("error").and_then(|e| decode_event(e).ok())
                    } else {
                        None
                    },
                    time: MessageTime {
                        created: ev.created,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.insert_message(&sid, m);
                let stuck = self.messages(&sid).iter().any(|m| {
                    m.kind == "assistant"
                        && m.content.iter().any(|c| matches!(c, Content::Tool(t) if t.state.status == "streaming" || t.state.status == "running"))
                });
                if stuck {
                    fx.push(Effect::MessagesSync(sid.clone()));
                }
                if self.sessions.contains_key(&sid) {
                    fx.push(Effect::SessionSync(sid.clone()));
                }
            }
            "session.viewed" => {
                if self.sessions.contains_key(&sid) {
                    fx.push(Effect::SessionSync(sid.clone()));
                }
            }
            "session.revert.staged" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.revert = d.get("revert").and_then(|r| decode_event(r).ok());
                }
            }
            "session.revert.cleared" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.revert = None;
                }
            }
            "session.revert.committed" => {
                let to = s("to");
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.revert = None;
                }
                if let Some(p) = self.pending.get_mut(&sid) {
                    p.retain(|i| i.id < to);
                }
                if let Some(list) = self.messages.get_mut(&sid)
                    && let Some(pos) = list.iter().position(|m| m.id >= to)
                {
                    list.truncate(pos);
                }
            }
            "session.compaction.delta" => {
                let text = s("text");
                if let Some(list) = self.messages.get_mut(&sid)
                    && let Some(m) = list
                        .iter_mut()
                        .rev()
                        .find(|m| m.kind == "compaction" && m.status.as_deref() == Some("running"))
                {
                    m.summary.get_or_insert_default().push_str(&text);
                    m.touch();
                }
            }
            "session.compaction.ended" => {
                let list = self.msgs(&sid);
                let summary = d
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let tokens: Option<TokenUsage> = d.get("tokens").and_then(|t| decode_event(t).ok());
                let reason = d
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let native = d.get("native").cloned();
                if let Some(m) = list
                    .iter_mut()
                    .rev()
                    .find(|m| m.kind == "compaction" && m.status.as_deref() == Some("running"))
                {
                    m.status = Some("completed".into());
                    m.summary = summary;
                    m.tokens = tokens;
                    m.reason = reason;
                    m.native = native;
                    m.cost = d.get("cost").and_then(|v| v.as_f64());
                    m.touch();
                } else {
                    list.push(Message {
                        id: ev.message_id(),
                        kind: "compaction".into(),
                        status: Some("completed".into()),
                        summary,
                        tokens,
                        reason,
                        native,
                        time: MessageTime {
                            created: ev.created,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                }
            }
            "session.compaction.failed" => {
                let input = d
                    .get("inputID")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(i) = &input {
                    self.remove_pending(&sid, i);
                }
                let error: SessionError = d
                    .get("error")
                    .and_then(|e| decode_event(e).ok())
                    .unwrap_or(SessionError {
                        kind: "compaction.failed".into(),
                        message: "Compaction failed before recording an error".into(),
                        ..Default::default()
                    });
                let reason = d
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("manual")
                    .to_string();
                let created = ev.created;
                let mid = ev.message_id();
                let list = self.msgs(&sid);
                if let Some(m) = list
                    .iter_mut()
                    .rev()
                    .find(|m| m.kind == "compaction" && m.status.as_deref() == Some("running"))
                {
                    m.status = Some("failed".into());
                    m.error = Some(error);
                    m.reason = Some(reason);
                    m.touch();
                } else {
                    list.push(Message {
                        id: input.unwrap_or(mid),
                        kind: "compaction".into(),
                        status: Some("failed".into()),
                        error: Some(error),
                        reason: Some(reason),
                        time: MessageTime {
                            created,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                }
            }
            kind if kind.starts_with("permission.") || kind.starts_with("form.") => {
                fx.extend(self.apply_prompt_event(ev))
            }
            "project.updated" => {}
            _ => {}
        }
        fx.extend(self.apply_catalog_event(ev));
        fx
    }
}
