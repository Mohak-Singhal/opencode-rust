//! Assistant part rows in `session_part`: reading them back into messages and writing them.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;

use super::BATCH;

/// A `session_message` row being read: `(id, type, data)` with `data` replaceable in place.
pub trait MessageRow {
    fn row(&mut self) -> (&str, &str, &mut String);
}

impl MessageRow for (String, String, String) {
    fn row(&mut self) -> (&str, &str, &mut String) {
        (&self.0, &self.1, &mut self.2)
    }
}

impl MessageRow for (i64, String, String, String) {
    fn row(&mut self) -> (&str, &str, &mut String) {
        (&self.1, &self.2, &mut self.3)
    }
}

impl MessageRow for (i64, String, String, String, String) {
    fn row(&mut self) -> (&str, &str, &mut String) {
        (&self.1, &self.2, &mut self.3)
    }
}

pub(super) fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

pub(super) fn any_rows(c: &Connection, table: &str) -> rusqlite::Result<bool> {
    Ok(
        c.query_row(&format!("SELECT 1 FROM {table} LIMIT 1"), [], |_| Ok(()))
            .optional()?
            .is_some(),
    )
}

/// `SessionHistory.withParts`: each assistant row whose message has `session_part` rows reads
/// them (in ordinal order) as its `data.content`, followed by any inline content the row still has.
/// Rows without parts keep their inline content.
pub fn with_parts<R: MessageRow>(c: &Connection, rows: &mut [R]) -> rusqlite::Result<()> {
    let ids: Vec<String> = rows
        .iter_mut()
        .filter_map(|r| {
            let (id, kind, _) = r.row();
            (kind == "assistant").then(|| id.to_string())
        })
        .collect();
    if ids.is_empty() || !any_rows(c, "session_part")? {
        return Ok(());
    }
    let mut by_message: HashMap<String, Vec<Value>> = HashMap::new();
    for chunk in ids.chunks(BATCH) {
        let mut s = c.prepare(&format!(
            "SELECT message_id, data FROM session_part WHERE message_id IN ({}) ORDER BY message_id ASC, ordinal ASC",
            placeholders(chunk.len())
        ))?;
        let found = s.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in found {
            let (message, data) = row?;
            by_message
                .entry(message)
                .or_default()
                .push(serde_json::from_str(&data).unwrap_or(Value::Null));
        }
    }
    if by_message.is_empty() {
        return Ok(());
    }
    for r in rows.iter_mut() {
        let (id, _, data) = r.row();
        let Some(parts) = by_message.get(id) else {
            continue;
        };
        let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        // 2.2.7: inline content written after the parts were split reads after them.
        let content = match obj.get("content") {
            Some(Value::Array(inline)) => parts.iter().chain(inline).cloned().collect(),
            _ => parts.clone(),
        };
        obj.insert("content".into(), Value::Array(content));
        *data = Value::Object(obj).to_string();
    }
    Ok(())
}

/// `insertParts`: a new message's assistant parts as `session_part` rows, ordinals from 0, created at the
/// message's creation and updated at the event's time.
pub fn insert_parts(
    c: &Connection,
    session: &str,
    message: &str,
    created: i64,
    updated: i64,
    parts: &[Value],
) -> rusqlite::Result<()> {
    for (ordinal, part) in parts.iter().enumerate() {
        let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
        let call_id = if kind == "tool" {
            part.get("id").and_then(Value::as_str)
        } else {
            None
        };
        c.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![message, session, ordinal as i64, kind, call_id, created, updated, part.to_string()],
        )?;
    }
    Ok(())
}

/// A message's `session_part` rows `(ordinal, data)` in ordinal order.
pub fn part_rows(c: &Connection, message: &str) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut s = c.prepare(
        "SELECT ordinal, data FROM session_part WHERE message_id = ? ORDER BY ordinal ASC",
    )?;

    s.query_map([message], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// `writeParts`: writes `content` over a message's existing part rows, touching only the rows that
/// changed: changed ordinals are updated, new parts appended after the last ordinal, stale ones deleted.
pub fn write_parts(
    c: &Connection,
    session: &str,
    message: &str,
    created: i64,
    existing: &[(i64, String)],
    content: &[Value],
) -> rusqlite::Result<()> {
    let mut next = existing.last().map(|p| p.0).unwrap_or(-1) + 1;
    for (index, part) in content.iter().enumerate() {
        let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
        let call_id = if kind == "tool" {
            part.get("id").and_then(Value::as_str)
        } else {
            None
        };
        let encoded = part.to_string();
        match existing.get(index) {
            None => {
                c.execute(
                    "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    params![message, session, next, kind, call_id, created, created, encoded],
                )?;
                next += 1;
            }
            Some((ordinal, current)) => {
                let same = serde_json::from_str::<Value>(current)
                    .map(|v| v == encoded)
                    .unwrap_or(false);
                if !same {
                    c.execute(
                        "UPDATE session_part SET type = ?, call_id = ?, data = ?, time_updated = ? WHERE message_id = ? AND ordinal = ?",
                        params![kind, call_id, encoded, created, message, ordinal],
                    )?;
                }
            }
        }
    }
    let stale: Vec<i64> = existing.iter().skip(content.len()).map(|p| p.0).collect();
    if !stale.is_empty() {
        let mut args: Vec<rusqlite::types::Value> = vec![message.to_string().into()];
        args.extend(stale.iter().map(|o| rusqlite::types::Value::Integer(*o)));
        c.execute(
            &format!(
                "DELETE FROM session_part WHERE message_id = ? AND ordinal IN ({})",
                placeholders(stale.len())
            ),
            params_from_iter(args),
        )?;
    }
    Ok(())
}
