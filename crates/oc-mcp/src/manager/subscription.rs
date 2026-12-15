//! MCP subscription follow state (`SubscribeError`, `Subscription`;
//! extracted from `manager.rs`, re-exported at `manager::`).

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};

/// Why `subscribe` cannot follow a server's events (`MCP.EventsUnavailableError`, `MCP.NotFoundError`).
/// Experimental: MCP Events is a draft extension.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubscribeError {
    #[error("MCP server not found: {0}")]
    NotFound(String),
    #[error("{message}")]
    EventsUnavailable { server: String, message: String },
}

/// `Mcp.SubscriptionStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionStatus {
    Pending,
    Active,
    /// `reason`: `unavailable`, `rejected` or `terminated`; `error` `{code, message}` for the last two.
    Ended {
        reason: String,
        error: Option<Value>,
    },
}

impl SubscriptionStatus {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            SubscriptionStatus::Pending => "pending",
            SubscriptionStatus::Active => "active",
            SubscriptionStatus::Ended { .. } => "ended",
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            SubscriptionStatus::Ended { reason, error } => {
                let mut out = json!({ "status": "ended", "reason": reason });
                if let Some(error) = error {
                    out["error"] = error.clone();
                }
                out
            }
            other => json!({ "status": other.kind() }),
        }
    }
}

/// An event type of a server, followed onto the bus as `experimental.mcp.event` (`Mcp.Subscription`).
/// Experimental: MCP Events is a draft extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// The same for every subscribe to this server, event name and arguments, within this Location.
    pub id: String,
    pub server: String,
    pub name: String,
    pub arguments: Option<Value>,
    pub status: SubscriptionStatus,
    /// Where it resumes from: the last cursor the server sent.
    pub cursor: Option<String>,
}

/// A subscription and whether the server skipped events since it was last delivered one.
pub(super) type Followed = Arc<Mutex<(Subscription, bool)>>;

/// `canonicalJson`: object keys sorted by UTF-16 code units, everything else as `JSON.stringify`.
pub(super) fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        other => other.to_string(),
    }
}

/// A broken, silent or closed event stream reopens after a delay growing from a second to this cap (`EVENT_REOPEN`).
pub(super) const EVENT_REOPEN_CAP: std::time::Duration = std::time::Duration::from_secs(30);

/// `String.prototype.localeCompare` approximation for ASCII names: case-insensitive first,
/// lowercase before uppercase on ties.
pub fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let la = a.to_lowercase();
    let lb = b.to_lowercase();
    la.cmp(&lb).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return match (x.is_lowercase(), y.is_lowercase()) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => x.cmp(&y),
                };
            }
        }
        a.len().cmp(&b.len())
    })
}
