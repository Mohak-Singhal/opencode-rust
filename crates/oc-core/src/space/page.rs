//! Snapshot and delta pages of a space, and the cursor format they continue from.

use oc_storage::space::Row;
use serde_json::{Value, json};

/// A page of a snapshot or a delta (`Space.Page`).
#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Snapshot {
        space: String,
        epoch: String,
        revision: i64,
        entries: Vec<(String, String)>,
        cursor: String,
        next: Option<String>,
    },
    Delta {
        space: String,
        epoch: String,
        revision: i64,
        entries: Vec<(String, String)>,
        cursor: String,
        next: Option<String>,
        deleted: Vec<String>,
    },
}

impl Page {
    pub fn space(&self) -> &str {
        match self {
            Page::Snapshot { space, .. } | Page::Delta { space, .. } => space,
        }
    }

    /// The wire page (`Space.Page`).
    pub fn to_value(&self) -> Value {
        match self {
            Page::Snapshot {
                space,
                epoch,
                revision,
                entries,
                cursor,
                next,
            } => {
                let mut v = json!({
                    "type": "snapshot",
                    "space": space,
                    "epoch": epoch,
                    "revision": revision,
                    "entries": entries_json(entries),
                    "cursor": cursor,
                });
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v
            }
            Page::Delta {
                space,
                epoch,
                revision,
                entries,
                cursor,
                next,
                deleted,
            } => {
                let mut v = json!({
                    "type": "delta",
                    "space": space,
                    "epoch": epoch,
                    "revision": revision,
                    "entries": entries_json(entries),
                    "cursor": cursor,
                    "deleted": deleted,
                });
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v
            }
        }
    }

    /// The number of rows the page read from the sync's budget.
    pub fn rows(&self) -> usize {
        match self {
            Page::Snapshot { entries, .. } => entries.len(),
            Page::Delta {
                entries, deleted, ..
            } => entries.len() + deleted.len(),
        }
    }
}

/// The entries as the wire lists them: `{ key, value }`, in revision order.
pub fn entries_json(entries: &[(String, String)]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|(k, v)| json!({ "key": k, "value": v }))
            .collect(),
    )
}

pub(super) fn entries(rows: &[Row]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|row| {
            row.value
                .as_ref()
                .map(|value| (row.key.clone(), value.clone()))
        })
        .collect()
}

pub(super) fn deleted(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.value.is_none())
        .map(|row| row.key.clone())
        .collect()
}

/// `epoch.revision`, or `epoch.revision.head` while a snapshot goes out. A cursor from another epoch, or one that does
/// not parse, is unusable.
pub(super) fn parse_cursor(epoch: &str, cursor: &str) -> Option<(i64, Option<i64>)> {
    let rest = cursor.strip_prefix(&format!("{epoch}."))?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() > 2 {
        return None;
    }
    let number = |part: &str| -> Option<i64> {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let since = number(parts[0])?;
    let head = match parts.get(1) {
        Some(part) => Some(number(part)?),
        None => None,
    };
    Some((since, head))
}
