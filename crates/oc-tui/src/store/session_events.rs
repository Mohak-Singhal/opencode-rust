//! Session events that add a transcript note: agent, model and location switches, instructions, synthetic
//! and skill messages, and shell runs.

use super::events::field;
use super::{Effect, Store, decode_event};
use crate::api::types::{Event, LocationRef, Message, MessageTime, ModelRef};
use serde_json::{Value, json};
use std::ops::ControlFlow;

/// A message of `kind` stamped with the event's id and time; the caller fills the rest.
fn note(ev: &Event, kind: &str) -> Message {
    Message {
        id: ev.message_id(),
        kind: kind.into(),
        time: MessageTime {
            created: ev.created,
            ..Default::default()
        },
        ..Default::default()
    }
}

impl Store {
    pub(super) fn on_agent_selected(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let previous = self.sessions.get(sid).and_then(|s| s.agent.clone());
        if let Some(info) = self.sessions.get_mut(sid) {
            info.agent = Some(field(d, "agent"));
        }
        let m = Message {
            agent: Some(field(d, "agent")),
            previous: previous.map(Value::String),
            ..note(ev, "agent-switched")
        };
        self.insert_message(sid, m);
    }

    /// Record the new model; breaks when the session's messages are not loaded.
    pub(super) fn on_model_selected(
        &mut self,
        ev: &Event,
        sid: &str,
        fx: &mut Vec<Effect>,
    ) -> ControlFlow<()> {
        let d = &ev.data;
        let model: Option<ModelRef> = d.get("model").and_then(|m| decode_event(m).ok());
        // The model it switched from: the event's `previous`, else the session's model so far.
        let previous = d
            .get("previous")
            .filter(|p| !p.is_null())
            .cloned()
            .or_else(|| {
                self.sessions
                    .get(sid)
                    .and_then(|s| s.model.as_ref())
                    .map(|m| json!(m))
            });
        if let Some(info) = self.sessions.get_mut(sid) {
            info.model = model.clone();
        }
        if !self.messages.contains_key(sid) {
            return ControlFlow::Break(());
        }
        let m = Message {
            model,
            previous,
            ..note(ev, "model-switched")
        };
        self.insert_message(sid, m);
        fx.push(Effect::MessageGet(sid.to_string(), ev.message_id()));
        ControlFlow::Continue(())
    }

    pub(super) fn on_session_moved(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let Some(current) = self.sessions.get(sid).cloned() else {
            return;
        };
        let location: LocationRef = d
            .get("location")
            .and_then(|l| decode_event(l).ok())
            .unwrap_or_default();
        let previous = json!({
            "location": current.location,
            "projectID": current.project_id,
            "subpath": current.subpath,
        });
        let Some(info) = self.sessions.get_mut(sid) else {
            return;
        };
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
            location: Some(location),
            previous: Some(previous),
            ..note(ev, "location-switched")
        };
        self.insert_message(sid, m);
    }

    /// Add an `Instructions updated` system note; breaks when the event has no text.
    pub(super) fn on_instructions_updated(&mut self, ev: &Event, sid: &str) -> ControlFlow<()> {
        let d = &ev.data;
        let Some(text) = d.get("text").and_then(|t| t.as_str()) else {
            return ControlFlow::Break(());
        };
        let keys: Vec<String> = d
            .get("delta")
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let m = Message {
            text: Some(text.to_string()),
            description: Some(format!("Instructions updated: {}", keys.join(", "))),
            metadata: ev.metadata.clone(),
            ..note(ev, "system")
        };
        self.insert_message(sid, m);
        ControlFlow::Continue(())
    }

    pub(super) fn on_synthetic(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let m = Message {
            text: Some(field(d, "text")),
            description: d
                .get("description")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            metadata: d.get("metadata").cloned(),
            ..note(ev, "synthetic")
        };
        self.insert_message(sid, m);
    }

    pub(super) fn on_skill_activated(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let m = Message {
            skill: Some(field(d, "id")),
            name: Some(field(d, "name")),
            text: Some(field(d, "text")),
            ..note(ev, "skill")
        };
        self.insert_message(sid, m);
    }

    /// Add a shell message, marking background runs in its metadata.
    pub(super) fn on_shell_started(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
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
            ..note(ev, "shell")
        };
        self.insert_message(sid, m);
    }

    /// Finish the latest shell message with the same shell id.
    pub(super) fn on_shell_ended(&mut self, ev: &Event, sid: &str) {
        let d = &ev.data;
        let shell = d.get("shell").cloned().unwrap_or(Value::Null);
        let shell_id = shell
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(list) = self.messages.get_mut(sid)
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
}
