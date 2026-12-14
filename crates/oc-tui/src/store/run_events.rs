//! Execution end, compaction, and revert events.

use super::events::field;
use super::{Effect, Store, decode_event};
use crate::api::types::{Content, Event, Message, MessageTime, SessionError, TokenUsage};
use std::ops::ControlFlow;

/// The event's `inputID`, if any.
fn input_id(ev: &Event) -> Option<String> {
    ev.data
        .get("inputID")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// The latest running compaction message.
fn running_compaction(list: &mut [Message]) -> Option<&mut Message> {
    list.iter_mut()
        .rev()
        .find(|m| m.kind == "compaction" && m.status.as_deref() == Some("running"))
}

impl Store {
    pub(super) fn on_compaction_started(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let input = input_id(ev);
        if let Some(i) = &input {
            self.remove_pending(sid, i);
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
        self.insert_message(sid, m);
    }

    /// Mark the session idle and add the outcome note; breaks for an interruption by shutdown.
    pub(super) fn on_execution_ended(
        &mut self,
        ev: &Event,
        sid: &str,
        fx: &mut Vec<Effect>,
    ) -> ControlFlow<()> {
        let d = &ev.data;
        self.active.insert(sid.to_string(), false);
        if let Some(list) = self.messages.get_mut(sid)
            && let Some(cur) = Self::active_assistant(list)
        {
            cur.retry = None;
            cur.touch();
        }
        if ev.kind == "session.execution.interrupted" && field(d, "reason") == "shutdown" {
            return ControlFlow::Break(());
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
        self.insert_message(sid, m);
        let stuck = self.messages(sid).iter().any(|m| {
            m.kind == "assistant"
                && m.content.iter().any(|c| matches!(c, Content::Tool(t) if t.state.status == "streaming" || t.state.status == "running"))
        });
        if stuck {
            fx.push(Effect::MessagesSync(sid.to_string()));
        }
        if self.sessions.contains_key(sid) {
            fx.push(Effect::SessionSync(sid.to_string()));
        }
        ControlFlow::Continue(())
    }

    /// Drop the revert and every pending input and message from `to` on.
    pub(super) fn on_revert_committed(&mut self, sid: &str, to: &str) {
        if let Some(info) = self.sessions.get_mut(sid) {
            info.revert = None;
        }
        if let Some(p) = self.pending.get_mut(sid) {
            p.retain(|i| i.id.as_str() < to);
        }
        if let Some(list) = self.messages.get_mut(sid)
            && let Some(pos) = list.iter().position(|m| m.id.as_str() >= to)
        {
            list.truncate(pos);
        }
    }

    pub(super) fn on_compaction_delta(&mut self, sid: &str, text: &str) {
        if let Some(list) = self.messages.get_mut(sid)
            && let Some(m) = running_compaction(list)
        {
            m.summary.get_or_insert_default().push_str(text);
            m.touch();
        }
    }

    /// Complete the running compaction, or add a completed one.
    pub(super) fn on_compaction_ended(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let list = self.msgs(sid);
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
        if let Some(m) = running_compaction(list) {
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

    /// Fail the running compaction, or add a failed one.
    pub(super) fn on_compaction_failed(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let input = input_id(ev);
        if let Some(i) = &input {
            self.remove_pending(sid, i);
        }
        let error: SessionError =
            d.get("error")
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
        let list = self.msgs(sid);
        if let Some(m) = running_compaction(list) {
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
}
