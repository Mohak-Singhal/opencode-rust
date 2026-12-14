//! Response envelopes, paging cursors and the server event record.

use super::session::LocationRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Envelope for location-scoped responses.
#[derive(Clone, Debug, Deserialize)]
pub struct LocationEnvelope<T> {
    #[serde(default)]
    pub location: Option<LocationRef>,
    pub data: T,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DataEnvelope<T> {
    pub data: T,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Cursor {
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Page<T> {
    pub data: Vec<T>,
    #[serde(default)]
    pub cursor: Cursor,
}

/// One event from `GET /api/event`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub created: i64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<LocationRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(default)]
    pub data: Value,
}

impl Event {
    pub fn str(&self, key: &str) -> Option<&str> {
        self.data.get(key)?.as_str()
    }
    pub fn session_id(&self) -> Option<&str> {
        self.str("sessionID")
    }
    /// `messageIDFromEvent`: `evt_` → `msg_`.
    pub fn message_id(&self) -> String {
        match self.id.strip_prefix("evt_") {
            Some(rest) => format!("msg_{rest}"),
            None => self.id.clone(),
        }
    }
}
