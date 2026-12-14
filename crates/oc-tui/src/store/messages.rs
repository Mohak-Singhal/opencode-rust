//! Message helpers (insert and edit by id), pending inbox items, and applying read results.

use super::Store;
use crate::api::types::{Content, InboxItem, Message, PartTime, ToolPart};
use serde_json::{Value, json};
use std::collections::HashSet;

impl Store {
    pub(super) fn msgs(&mut self, sid: &str) -> &mut Vec<Message> {
        self.messages.entry(sid.to_string()).or_default()
    }

    pub(super) fn insert_message(&mut self, sid: &str, m: Message) {
        let list = self.msgs(sid);
        if list.iter().any(|x| x.id == m.id) {
            return;
        }
        list.push(m);
    }

    pub(super) fn edit_assistant(&mut self, sid: &str, mid: &str, f: impl FnOnce(&mut Message)) {
        if let Some(list) = self.messages.get_mut(sid)
            && let Some(m) = list.iter_mut().rev().find(|m| m.id == mid)
            && m.kind == "assistant"
        {
            f(m);
            m.touch();
        }
    }

    pub(super) fn edit_tool(
        &mut self,
        sid: &str,
        mid: &str,
        tid: &str,
        f: impl FnOnce(&mut ToolPart),
    ) {
        self.edit_assistant(sid, mid, |m| {
            if let Some(Content::Tool(t)) = m
                .content
                .iter_mut()
                .rev()
                .find(|c| matches!(c, Content::Tool(t) if t.id == tid))
            {
                f(t);
            }
        });
    }

    pub(super) fn edit_text(&mut self, sid: &str, mid: &str, f: impl FnOnce(&mut String)) {
        self.edit_assistant(sid, mid, |m| {
            if let Some(Content::Text { text, .. }) = m
                .content
                .iter_mut()
                .rev()
                .find(|c| matches!(c, Content::Text { .. }))
            {
                f(text);
            }
        });
    }

    pub(super) fn edit_reasoning(
        &mut self,
        sid: &str,
        mid: &str,
        f: impl FnOnce(&mut String, &mut Option<Value>, &mut Option<PartTime>),
    ) {
        self.edit_assistant(sid, mid, |m| {
            if let Some(Content::Reasoning { text, native, time }) = m.content.iter_mut().rev().find(|c| {
                matches!(c, Content::Reasoning { time, .. } if time.as_ref().and_then(|t| t.completed).is_none())
            }) {
                f(text, native, time);
            }
        });
    }

    pub(super) fn active_assistant(list: &mut [Message]) -> Option<&mut Message> {
        list.iter_mut()
            .rev()
            .find(|m| m.kind == "assistant" && m.time.completed.is_none())
    }

    pub(super) fn remove_pending(&mut self, sid: &str, inbox: &str) {
        if let Some(p) = self.pending.get_mut(sid) {
            p.retain(|i| i.id != inbox);
        }
    }

    pub fn pending_has_input(&self, sid: &str, inbox: &str) -> bool {
        self.pending
            .get(sid)
            .is_some_and(|p| p.iter().any(|i| i.id == inbox && i.kind != "compaction"))
    }

    fn materialize(&mut self, item: &InboxItem) {
        if item.kind != "user" && item.kind != "synthetic" {
            return;
        }
        let mut obj = item.payload.as_object().cloned().unwrap_or_default();
        obj.insert("id".into(), json!(item.id));
        obj.insert("type".into(), json!(item.kind));
        obj.insert("time".into(), json!({ "created": item.time.created }));
        let Some(row) = Message::from_value(Value::Object(obj)) else {
            return;
        };
        let list = self.msgs(&item.session_id);
        match list.iter().position(|m| m.id == row.id) {
            Some(i) => list[i] = row,
            None => list.push(row),
        }
    }

    /// Upsert an admitted inbox item into pending and the transcript.
    pub fn admit_local(&mut self, item: InboxItem) {
        let p = self.pending.entry(item.session_id.clone()).or_default();
        match p.iter().position(|e| e.id == item.id) {
            Some(i) => p[i] = item.clone(),
            None => p.push(item.clone()),
        }
        if item.kind == "compaction" {
            return;
        }
        self.materialize(&item);
    }

    /// Remove an inbox item from pending and the visible transcript.
    pub fn retract_local(&mut self, sid: &str, inbox: &str) {
        self.remove_pending(sid, inbox);
        if let Some(list) = self.messages.get_mut(sid) {
            list.retain(|m| m.id != inbox);
        }
    }

    /// `pending.status`: where a pending user prompt stands.
    pub fn pending_status(&self, sid: &str, inbox: &str) -> Option<&'static str> {
        let pending = self.pending.get(sid)?;
        let item = pending.iter().find(|e| e.id == inbox && e.kind == "user")?;
        if item.delivery == "queue" {
            return Some("queued");
        }
        let messages = self.messages(sid);
        let boundary = messages.iter().rposition(|m| m.kind == "idle");
        if !self.is_running(sid) {
            return Some(match boundary {
                Some(b) if item.time.created <= messages[b].time.created => "stranded",
                _ => "starting",
            });
        }
        let start = boundary.map(|b| b + 1).unwrap_or(0);
        let steering = messages[start..]
            .iter()
            .any(|m| m.kind == "user" && !pending.iter().any(|o| o.id == m.id));
        Some(if steering { "steering" } else { "starting" })
    }

    // ---- read results ------------------------------------------------------

    pub fn apply_messages(&mut self, sid: &str, mut fetched: Vec<Message>, next: Option<String>) {
        fetched.reverse();
        let ids: HashSet<String> = fetched.iter().map(|m| m.id.clone()).collect();
        let admitted: HashSet<String> = self
            .pending
            .get(sid)
            .map(|p| {
                p.iter()
                    .filter(|i| i.kind == "user" || i.kind == "synthetic")
                    .map(|i| i.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let local: Vec<Message> = self
            .messages(sid)
            .iter()
            .filter(|m| {
                !ids.contains(&m.id) && (self.outbox.contains(&m.id) || admitted.contains(&m.id))
            })
            .cloned()
            .collect();
        // 2.2.7 (#61679): the transcript only holds delivered input, so a pending row it contains missed its
        // `inbox.delivered` event (and maybe its enqueued echo) while the event stream was down.
        for id in admitted.iter().filter(|id| ids.contains(*id)) {
            self.outbox.remove(id);
            self.remove_pending(sid, id);
        }
        fetched.extend(local);
        self.messages.insert(sid.to_string(), fetched);
        self.message_cursor.insert(sid.to_string(), next);
        self.loaded.insert(format!("session.message:{sid}"));
    }

    /// Prepend an older page of messages (`loadMore`).
    pub fn prepend_messages(&mut self, sid: &str, mut older: Vec<Message>, next: Option<String>) {
        older.reverse();
        let existing = self.messages.remove(sid).unwrap_or_default();
        let ids: HashSet<String> = existing.iter().map(|m| m.id.clone()).collect();
        older.retain(|m| !ids.contains(&m.id));
        older.extend(existing);
        self.messages.insert(sid.to_string(), older);
        self.message_cursor.insert(sid.to_string(), next);
    }

    pub fn apply_pending(&mut self, sid: &str, snapshot: Vec<InboxItem>) {
        for i in &snapshot {
            self.outbox.remove(&i.id);
        }
        let inflight: Vec<InboxItem> = self
            .pending
            .get(sid)
            .map(|p| {
                p.iter()
                    .filter(|i| self.outbox.contains(&i.id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut merged = snapshot;
        merged.extend(inflight);
        self.pending.insert(sid.to_string(), merged.clone());
        for item in merged {
            self.materialize(&item);
        }
        self.loaded.insert(format!("session.pending:{sid}"));
    }

    pub fn apply_active(&mut self, active: &Value) {
        self.active.clear();
        if let Some(o) = active.as_object() {
            for k in o.keys() {
                self.active.insert(k.clone(), true);
            }
        }
    }
}
