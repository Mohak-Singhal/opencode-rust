//! V2 event reduction: the top-level `apply` plus inbox and compaction events.

use super::commits::{
    CATALOG_EVENTS, compaction_commit, compaction_error, compaction_summary, data_str,
    error_message, message_id_from_event, shell_commit, shell_terminal, skill_commit,
};
use super::fragments::key;
use super::{Out, Transport};
use crate::api::types::{Event, FormInfo};
use crate::mini::types::{
    Delivery, EntryKind, FooterPatch, FooterPhase, MiniForm, ModelSel, Phase, Source, StreamCommit,
    ToolStateKind, Usage,
};
use crate::store::decode_event;
use serde_json::Value;

impl Transport {
    /// `apply(attempt, event)`.
    pub fn apply(&mut self, event: &Event, location: Option<&str>) {
        if self.closed {
            return;
        }
        let kind = event.kind.as_str();
        let data = &event.data;
        if CATALOG_EVENTS.contains(&kind) {
            if let (Some(loc), Some(ev)) = (location, event.location.as_ref())
                && ev.directory != loc
            {
                return;
            }
            self.out.push(Out::CatalogRefresh);
            return;
        }
        let source = if kind == "form.created" {
            data.get("form")
                .and_then(|f| f.get("sessionID"))
                .and_then(|s| s.as_str())
        } else {
            data.get("sessionID").and_then(|s| s.as_str())
        };
        if source == Some("global")
            && matches!(kind, "form.created" | "form.replied" | "form.cancelled")
        {
            let same = event
                .location
                .as_ref()
                .is_some_and(|l| Some(l.directory.as_str()) == location);
            if !same {
                return;
            }
            if kind == "form.created" {
                if let Ok(form) = decode_event::<FormInfo>(data.get("form").unwrap_or(&Value::Null))
                    && !self.global_forms.iter().any(|f| f.form.id == form.id)
                {
                    self.global_forms.push(MiniForm {
                        form,
                        location: location.map(str::to_string),
                    });
                }
            } else {
                let id = data_str(data, "id").to_string();
                self.global_forms.retain(|f| f.form.id != id);
            }
            self.sync_blockers();
            return;
        }
        if source != Some(self.session_id.as_str()) {
            if let Some(s) = source {
                let jobs = self.subagents.foreign(s, event);
                self.push_subagent_jobs(jobs);
            }
            return;
        }
        let jobs = self.subagents.main(event);
        self.push_subagent_jobs(jobs);
        let am = data_str(data, "assistantMessageID").to_string();
        match kind {
            "session.renamed" => self.out.push(Out::Title(data_str(data, "title").into())),
            kind if kind.starts_with("session.inbox.") => self.apply_inbox_event(event),
            "session.step.started" => {
                let m = data.get("model").cloned().unwrap_or(Value::Null);
                self.step_model = Some(ModelSel {
                    provider_id: data_str(&m, "providerID").into(),
                    model_id: data_str(&m, "id").into(),
                });
                self.patch(Some(FooterPhase::Running), Some("assistant responding"));
            }
            "session.skill.activated" => {
                let mid = message_id_from_event(&event.id);
                if self.wait.as_ref().is_some_and(|w| w.message_id == mid) {
                    self.promote_wait(true, None);
                }
                if self.skill_messages.contains(&mid) {
                    return;
                }
                self.skill_messages.insert(mid.clone());
                if self.show_tools() {
                    let name = data_str(data, "name").to_string();
                    self.write(vec![skill_commit(&mid, &name, &mid)], None);
                }
            }
            kind if kind.starts_with("session.compaction.") => self.apply_compaction_event(event),
            "session.shell.started" => {
                let shell = data.get("shell").cloned().unwrap_or(Value::Null);
                let sid = data_str(&shell, "id").to_string();
                let command = data_str(&shell, "command").to_string();
                self.shell_commands.insert(sid.clone(), command.clone());
                if let Some(w) = self.shell_wait.as_mut()
                    && w.event_id == event.id
                {
                    w.id = Some(sid.clone());
                }
                if self.shell_started.contains(&sid) {
                    return;
                }
                self.shell_started.insert(sid.clone());
                self.write(
                    vec![shell_commit(
                        &sid,
                        &command,
                        "running shell",
                        Phase::Start,
                        ToolStateKind::Running,
                        None,
                    )],
                    Some(FooterPatch {
                        phase: Some(FooterPhase::Running),
                        status: Some("running shell".into()),
                        ..Default::default()
                    }),
                );
            }
            "session.shell.ended" => {
                let shell = data.get("shell").cloned().unwrap_or(Value::Null);
                let sid = data_str(&shell, "id").to_string();
                let command = self
                    .shell_commands
                    .get(&sid)
                    .cloned()
                    .unwrap_or(data_str(&shell, "command").to_string());
                let mut commits = Vec::new();
                if !self.shell_started.contains(&sid) {
                    self.shell_started.insert(sid.clone());
                    if !command.is_empty() {
                        commits.push(shell_commit(
                            &sid,
                            &command,
                            "running shell",
                            Phase::Start,
                            ToolStateKind::Running,
                            None,
                        ));
                    }
                }
                if !self.shell_ended.contains(&sid) {
                    self.shell_ended.insert(sid.clone());
                    commits.extend(shell_terminal(
                        &sid,
                        &command,
                        &shell,
                        data.get("output").unwrap_or(&Value::Null),
                    ));
                }
                let owned = self
                    .shell_wait
                    .as_ref()
                    .is_some_and(|w| w.id.as_deref() == Some(&sid));
                let patch = if owned || self.wait.is_some() || self.shell_wait.is_some() {
                    None
                } else {
                    Some(FooterPatch {
                        phase: Some(FooterPhase::Idle),
                        status: Some(String::new()),
                        ..Default::default()
                    })
                };
                self.write(commits, patch);
                if owned && let Some(w) = self.shell_wait.as_mut() {
                    w.resolved = true;
                }
            }
            kind if kind.starts_with("session.text.")
                || kind.starts_with("session.reasoning.")
                || kind.starts_with("session.tool.") =>
            {
                self.apply_stream_event(event)
            }
            kind if kind.starts_with("permission.") || kind.starts_with("form.") => {
                self.apply_prompt_event(event)
            }
            "session.step.ended" => {
                let t = data.get("tokens").cloned().unwrap_or(Value::Null);
                let n = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
                let total = n(&t, "input")
                    + n(&t, "output")
                    + n(&t, "reasoning")
                    + t.get("cache")
                        .map(|c| n(c, "read") + n(c, "write"))
                        .unwrap_or(0.0);
                let limit = self.step_model.take().and_then(|m| {
                    self.context_limits
                        .get(&key(&m.provider_id, &m.model_id))
                        .copied()
                });
                if !self.show_tools() {
                    self.flush_quiet_text(&am);
                }
                let cost = data
                    .get("cost")
                    .and_then(|c| c.as_f64())
                    .filter(|c| *c != 0.0);
                let usage = if total > 0.0 || cost.is_some() {
                    Some(Usage {
                        tokens: total,
                        percent: limit.map(|l| ((total / l) * 100.0).round() as i64),
                        cost,
                    })
                } else {
                    None
                };
                self.write(
                    vec![],
                    Some(FooterPatch {
                        usage: Some(usage),
                        ..Default::default()
                    }),
                );
            }
            "session.step.failed" => {
                self.step_model = None;
                if !self.show_tools() {
                    self.flush_quiet_text(&am);
                }
                let rendered = self.errors.contains(&am);
                self.errors.insert(am.clone());
                if let Some(w) = self.wait.as_mut() {
                    w.failure_rendered = true;
                }
                if rendered {
                    return;
                }
                let err = data.get("error").cloned().unwrap_or(Value::Null);
                self.write(
                    vec![StreamCommit {
                        kind: EntryKind::Error,
                        source: Source::System,
                        text: error_message(&err),
                        phase: Phase::Start,
                        message_id: Some(am),
                        ..Default::default()
                    }],
                    None,
                );
            }
            "session.execution.started" => {
                self.execution_epoch += 1;
                self.root_active = true;
                self.write(
                    vec![],
                    Some(FooterPatch {
                        phase: Some(FooterPhase::Running),
                        ..Default::default()
                    }),
                );
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                self.execution_epoch += 1;
                if !self.show_tools() {
                    let ids: Vec<String> = self.quiet_text.keys().cloned().collect();
                    for id in ids {
                        self.flush_quiet_text(&id);
                    }
                }
                self.paint_idle("");
                let Some(w) = self.wait.as_mut() else { return };
                if w.interrupted
                    && kind == "session.execution.interrupted"
                    && data_str(data, "reason") == "user"
                {
                    return;
                }
                if kind == "session.execution.failed" {
                    if !w.failure_rendered {
                        w.terminal_error =
                            Some(error_message(data.get("error").unwrap_or(&Value::Null)));
                    }
                    return;
                }
                if kind == "session.execution.interrupted" {
                    w.terminal_error =
                        Some(format!("Session interrupted: {}", data_str(data, "reason")));
                }
            }
            _ => {}
        }
    }

    fn apply_inbox_event(&mut self, event: &Event) {
        let data = &event.data;
        match event.kind.as_str() {
            "session.inbox.enqueued" => {
                let item = data.get("item").cloned().unwrap_or(Value::Null);
                if data_str(&item, "type") != "user" {
                    return;
                }
                let mut merged = item.clone();
                if let Some(o) = merged.as_object_mut() {
                    o.insert("id".into(), Value::String(data_str(data, "inboxID").into()));
                }
                self.merge_pending(&merged);
            }
            "session.inbox.delivered" => {
                let inbox = data_str(data, "inboxID").to_string();
                if self.wait.is_some() {
                    self.promote_wait(true, Some(&inbox));
                }
                self.admitted.remove(&inbox);
                self.promoted.insert(inbox.clone());
                let pending = self.pending.shift_remove(&inbox);
                self.sync_pending();
                if let Some((q, files)) = pending {
                    self.render_user(&q.message_id, &q.prompt.text, &files, &q.skills, true);
                }
                self.patch(Some(FooterPhase::Running), Some("waiting for assistant"));
            }
            "session.inbox.delivery.changed" => {
                let inbox = data_str(data, "inboxID").to_string();
                if let Some(p) = self.pending.get_mut(&inbox) {
                    p.0.delivery = Delivery::parse(data_str(data, "delivery"));
                    self.sync_pending();
                }
            }
            "session.inbox.cancelled" => {
                let inbox = data_str(data, "inboxID").to_string();
                self.admitted.remove(&inbox);
                if self.pending.shift_remove(&inbox).is_some() {
                    self.sync_pending();
                }
            }
            _ => {}
        }
    }

    fn apply_compaction_event(&mut self, event: &Event) {
        let data = &event.data;
        match event.kind.as_str() {
            "session.compaction.started" => {
                let mid = data
                    .get("inputID")
                    .and_then(|i| i.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| message_id_from_event(&event.id));
                self.active_compaction = Some(mid.clone());
                if self.message_ids.contains(&mid) {
                    return;
                }
                self.message_ids.insert(mid.clone());
                self.write(
                    vec![compaction_commit(&mid)],
                    Some(FooterPatch {
                        phase: Some(FooterPhase::Running),
                        status: Some("compacting session".into()),
                        ..Default::default()
                    }),
                );
            }
            "session.compaction.delta" => {
                let Some(mid) = self.active_compaction.clone() else {
                    return;
                };
                let text = data_str(data, "text").to_string();
                if self
                    .fragments
                    .delta(&mid, "compaction:summary", &text)
                    .is_none()
                {
                    return;
                }
                self.write(vec![compaction_summary(&mid, &text, Phase::Progress)], None);
            }
            "session.compaction.ended" => {
                let Some(mid) = self.active_compaction.take() else {
                    return;
                };
                let text = data_str(data, "text").to_string();
                let update = self.fragments.end(&mid, "compaction:summary", &text);
                let mut commits = Vec::new();
                if text.len() > update.previous.len() {
                    commits.push(compaction_summary(
                        &mid,
                        text.get(update.previous.len()..).unwrap_or_default(),
                        Phase::Progress,
                    ));
                }
                commits.push(compaction_summary(&mid, "", Phase::Final));
                self.write(commits, None);
            }
            "session.compaction.failed" => {
                let Some(mid) = self.active_compaction.take() else {
                    return;
                };
                let err = data.get("error").cloned().unwrap_or(Value::Null);
                if data_str(&err, "type") == "aborted" {
                    self.write(vec![compaction_summary(&mid, "", Phase::Final)], None);
                    return;
                }
                self.write(
                    vec![
                        compaction_summary(&mid, "", Phase::Final),
                        compaction_error(&mid, data_str(&err, "message")),
                    ],
                    None,
                );
            }
            _ => {}
        }
    }
}
