//! Stream continuation: the [`Checkpoint`] a stream resumes from and the continuation request body.

use crate::json::Object;
use crate::route::framing::Frame;
use serde_json::{Value, json};

/// What `GoogleInteractions.transport` tracks over one request's frames to decide whether it may continue the
/// response from a checkpoint.
#[derive(Debug, Default)]
pub struct Checkpoint {
    /// The latest `continuation_token`, starting from the one the request resumed from.
    pub token: Option<String>,
    /// The interaction that owns the request (`interaction_id` / `interaction.id`).
    pub owner: Option<String>,
    pub status: Option<String>,
    /// Output arrived after the latest token, so resuming from it would replay that output.
    pub content_since_token: bool,
    /// `interaction.completed` arrived.
    pub terminal: bool,
    /// Function calls started and not yet stopped.
    pub pending_tools: std::collections::BTreeSet<i64>,
}

impl Checkpoint {
    pub fn new(token: Option<String>) -> Self {
        Self {
            token,
            ..Default::default()
        }
    }

    /// Observe one frame. A frame that does not decode changes nothing (the parser fails on it).
    pub fn observe(&mut self, frame: &Frame) {
        let parsed;
        let event = match frame {
            Frame::Json(value) => value,
            Frame::Text(text) => match serde_json::from_str::<Value>(text) {
                Ok(value) => {
                    parsed = value;
                    &parsed
                }
                Err(_) => return,
            },
        };
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
        let non_empty = |v: Option<&Value>| match v {
            Some(Value::Array(items)) => !items.is_empty(),
            Some(Value::String(s)) => !s.is_empty(),
            _ => false,
        };
        let index = event.get("index").and_then(Value::as_i64);
        match event.get("event_type").and_then(Value::as_str) {
            Some("interaction.created") => {
                self.owner = text(event.get("interaction").and_then(|i| i.get("id")))
            }
            Some("interaction.status_update") => {
                self.status = text(event.get("status"));
                if let Some(owner) = text(event.get("interaction_id")) {
                    self.owner = Some(owner);
                }
                if let Some(token) = text(event.get("continuation_token")).filter(|t| !t.is_empty())
                    && self.token.as_ref() != Some(&token)
                {
                    self.token = Some(token);
                    self.content_since_token = false;
                }
            }
            Some("interaction.completed") => {
                self.terminal = true;
                let interaction = event.get("interaction");
                self.status = text(interaction.and_then(|i| i.get("status")));
                if let Some(owner) = text(interaction.and_then(|i| i.get("id"))) {
                    self.owner = Some(owner);
                }
                if let Some(token) = text(interaction.and_then(|i| i.get("continuation_token")))
                    .filter(|t| !t.is_empty())
                {
                    self.token = Some(token);
                    self.content_since_token = false;
                }
            }
            Some("step.start") => {
                let Some(index) = index else { return };
                let step = event.get("step");
                if step.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("function_call")
                {
                    self.pending_tools.insert(index);
                }
                if self.pending_tools.contains(&index)
                    || non_empty(step.and_then(|s| s.get("content")))
                    || non_empty(step.and_then(|s| s.get("summary")))
                    || non_empty(step.and_then(|s| s.get("signature")))
                {
                    self.content_since_token = true;
                }
            }
            Some("step.delta") => self.content_since_token = true,
            Some("step.stop") if index.is_some_and(|i| self.pending_tools.remove(&i)) => {
                self.content_since_token = true;
            }
            _ => {}
        }
    }
}

/// The next request of a continued response: `{...body, continuation_token, ...(store && owner ? {input: undefined,
/// previous_interaction_id: owner} : {})}`. The body object holds every key `fromRequest` writes, unset ones too, so
/// `previous_interaction_id` keeps its slot after `store` and `continuation_token` goes last.
pub fn continuation_body(body: &Value, token: &str, owner: Option<&str>) -> Value {
    const ORDER: [&str; 10] = [
        "model",
        "input",
        "stream",
        "store",
        "previous_interaction_id",
        "system_instruction",
        "service_tier",
        "safety_settings",
        "tools",
        "generation_config",
    ];
    let mut next = body.as_object().cloned().unwrap_or_default();
    next.shift_remove("continuation_token");
    if let (Some(true), Some(owner)) = (next.get("store").and_then(Value::as_bool), owner) {
        next.shift_remove("input");
        next.insert("previous_interaction_id".into(), json!(owner));
    }
    let mut out = Object::new();
    for key in ORDER {
        if let Some(value) = next.shift_remove(key) {
            out.insert(key.into(), value);
        }
    }
    out.extend(next);
    out.insert("continuation_token".into(), json!(token));
    Value::Object(out)
}
