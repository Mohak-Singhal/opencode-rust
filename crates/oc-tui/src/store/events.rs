//! Server event projection: the top-level `apply` dispatch.
//!
//! Handlers that can stop early return `ControlFlow::Break`, which makes `apply` return without the trailing
//! catalog projection, as the inline `return fx` it replaces did.

use super::{Catalog, Effect, Store, decode_event};
use crate::api::types::{Event, JobInfo, Retry};
use serde_json::Value;

/// The string field `k` of event data, or `""`.
pub(super) fn field(d: &Value, k: &str) -> String {
    d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

impl Store {
    /// Apply one server event. Returns follow-up reads.
    pub fn apply(&mut self, ev: &Event) -> Vec<Effect> {
        self.generation += 1;
        let mut fx = Vec::new();
        let sid = ev.session_id().unwrap_or("").to_string();
        let d = &ev.data;
        let s = |k: &str| field(d, k);
        match ev.kind.as_str() {
            "server.connected" => self.on_server_connected(&mut fx),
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
            "session.agent.selected" => self.on_agent_selected(ev, &sid),
            "session.model.selected" => {
                if self.on_model_selected(ev, &sid, &mut fx).is_break() {
                    return fx;
                }
            }
            "session.renamed" => {
                if let Some(info) = self.sessions.get_mut(&sid) {
                    info.title = Some(s("title"));
                } else {
                    fx.push(Effect::SessionSync(sid.clone()));
                }
            }
            "session.permissions" => {}
            "session.moved" => self.on_session_moved(ev, &sid),
            kind if kind.starts_with("session.inbox.") => fx.extend(self.apply_inbox_event(ev)),
            "session.instructions.updated" => {
                if self.on_instructions_updated(ev, &sid).is_break() {
                    return fx;
                }
            }
            "session.synthetic" => self.on_synthetic(ev, &sid),
            "session.skill.activated" => self.on_skill_activated(ev, &sid),
            "session.shell.started" => self.on_shell_started(ev, &sid),
            "session.shell.ended" => self.on_shell_ended(ev, &sid),
            kind if kind.starts_with("session.step.") => fx.extend(self.apply_step_event(ev)),
            kind if kind.starts_with("session.text.")
                || kind.starts_with("session.tool.")
                || kind.starts_with("session.reasoning.") =>
            {
                fx.extend(self.apply_stream_event(ev))
            }
            "session.retry.scheduled" => self.on_retry_scheduled(ev, &sid),
            "session.execution.started" => {
                self.active.insert(sid.clone(), true);
            }
            "session.compaction.started" => self.on_compaction_started(ev, &sid),
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                if self.on_execution_ended(ev, &sid, &mut fx).is_break() {
                    return fx;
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
            "session.revert.committed" => self.on_revert_committed(&sid, &s("to")),
            "session.compaction.delta" => self.on_compaction_delta(&sid, &s("text")),
            "session.compaction.ended" => self.on_compaction_ended(ev, &sid),
            "session.compaction.failed" => self.on_compaction_failed(ev, &sid),
            kind if kind.starts_with("permission.") || kind.starts_with("form.") => {
                fx.extend(self.apply_prompt_event(ev))
            }
            "project.updated" => {}
            _ => {}
        }
        fx.extend(self.apply_catalog_event(ev));
        fx
    }

    /// Resync after (re)connecting, including every synced job tree.
    fn on_server_connected(&mut self, fx: &mut Vec<Effect>) {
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

    fn on_retry_scheduled(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let r = Retry {
            attempt: d.get("attempt").and_then(|v| v.as_i64()).unwrap_or(0),
            at: d.get("at").and_then(|v| v.as_i64()).unwrap_or(0),
            error: d
                .get("error")
                .and_then(|e| decode_event(e).ok())
                .unwrap_or_default(),
        };
        self.edit_assistant(sid, &field(d, "assistantMessageID"), move |m| {
            m.retry = Some(r)
        });
    }
}
