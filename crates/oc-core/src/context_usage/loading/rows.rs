//! Reading session rows, blobs and compaction state from the database.

use super::super::{Error, Result};
use crate::context_usage::wire::{
    BlobMeta, RowMsg, is_tool_file_ref, ref_hash, str_at, to_model_ref,
};
use oc_schema::types::ModelRef;
use oc_storage::Database;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

fn decode_rows(
    db: &Database,
    rows: &mut Vec<(i64, String, String, String)>,
) -> Result<Vec<(i64, RowMsg)>> {
    let meta: HashMap<String, oc_storage::stored::Meta> =
        db.with(|c| oc_storage::stored::keep_refs(c, rows))?;
    let mut out = Vec::new();
    for (seq, id, kind, data) in rows.drain(..) {
        let mut value: Value =
            serde_json::from_str(&data).map_err(|_| Error::MessageDecode(id.clone()))?;
        if kind == "user"
            && let Some(files) = value.get_mut("files").and_then(Value::as_array_mut)
        {
            oc_storage::stored::describe(files, &meta);
        }
        out.push((
            seq,
            RowMsg {
                id,
                kind,
                data: value,
            },
        ));
    }
    Ok(out)
}

fn fetch_rows(
    db: &Database,
    session_id: &str,
    from: Option<i64>,
    to: Option<i64>,
) -> Result<Vec<(i64, RowMsg)>> {
    let mut rows: Vec<(i64, String, String, String)> = db.with(|c| {
        let mut s = c.prepare(
            "SELECT seq, id, type, data FROM session_message WHERE session_id = ?1 \
             AND (?2 IS NULL OR seq >= ?2) AND (?3 IS NULL OR seq <= ?3) ORDER BY seq ASC",
        )?;
        s.query_map(rusqlite::params![session_id, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    decode_rows(db, &mut rows)
}

pub(super) fn load_instruction_blobs(
    db: &Database,
    initial: Option<&Value>,
) -> std::collections::BTreeMap<String, Value> {
    let mut out = std::collections::BTreeMap::new();
    let Some(Value::Object(entries)) = initial else {
        return out;
    };
    for (key, hash) in entries {
        let Some(hash) = hash.as_str() else { continue };
        let value: Option<Option<String>> = db
            .with(|c| {
                c.query_row(
                    "SELECT value FROM instruction_blob WHERE hash = ?",
                    [hash],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap_or(None);
        if let Some(Some(text)) = value
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            out.insert(key.clone(), v);
        }
    }
    out
}

pub(super) fn load_tool_blob_meta(db: &Database, msgs: &[RowMsg]) -> HashMap<String, BlobMeta> {
    let mut hashes: HashSet<String> = HashSet::new();
    for m in msgs {
        if m.kind != "assistant" {
            continue;
        }
        let Some(content) = m.field("content").as_array() else {
            continue;
        };
        for p in content {
            if p.get("type").and_then(Value::as_str) != Some("tool") {
                continue;
            }
            let state = p.get("state");
            let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
            if !matches!(status, Some("completed") | Some("error")) {
                continue;
            }
            if let Some(items) = state
                .and_then(|s| s.get("content"))
                .and_then(Value::as_array)
            {
                for c in items.iter().filter(|c| is_tool_file_ref(c)) {
                    hashes.insert(ref_hash(&str_at(c, "uri")));
                }
            }
        }
    }
    let mut meta: HashMap<String, BlobMeta> = HashMap::new();
    if hashes.is_empty() {
        return meta;
    }
    let list: Vec<&String> = hashes.iter().collect();
    for chunk in list.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        type BlobMetaRow = (String, i64, Option<i64>, Option<i64>, String);
        let rows: Vec<BlobMetaRow> = db
            .with(|c| {
                let mut s = c.prepare(&format!(
                    "SELECT hash, bytes, width, height, mime FROM blob WHERE hash IN ({placeholders})"
                ))?;
                s.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (hash, bytes, width, height, mime) in rows {
            meta.insert(
                hash,
                BlobMeta {
                    bytes,
                    width,
                    height,
                    mime,
                },
            );
        }
    }
    meta
}

pub(super) fn hydrate_recent_text(
    db: &Database,
    session_id: &str,
    first_seq: i64,
    first: &mut RowMsg,
) -> Result<()> {
    let keep_id = first
        .metadata()
        .and_then(|m| m.get("keepID"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !keep_id.starts_with("msg_") {
        return Ok(());
    }
    let start: Option<i64> = db.with(|c| {
        c.query_row(
            "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
            [session_id, keep_id.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .optional()
    })?;
    let Some(start) = start else {
        return Ok(());
    };
    let rows = fetch_rows(db, session_id, Some(start), Some(first_seq - 1))?;
    let recent = rows
        .iter()
        .filter(|(seq, _)| *seq < first_seq)
        .map(|(_, m)| {
            oc_schema::Message::from_row(&m.id, &m.kind, &m.data.to_string())
                .map(|typed| crate::recent_text::message_to_text(&typed))
                .unwrap_or_default()
        })
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(obj) = first.data.as_object_mut() {
        let entry = obj
            .entry("metadata".to_string())
            .or_insert_with(|| json!({}));
        if let Some(md) = entry.as_object_mut() {
            md.insert("recent".into(), Value::String(recent));
        }
    }
    Ok(())
}

/// What the loader reads from `session_v2` and `instruction_state`.
pub(super) struct SessionHeader {
    pub(super) model: Option<ModelRef>,
    pub(super) epoch_start: Option<i64>,
    pub(super) initial_values: Option<Value>,
}

/// The last assistant model text and the completed compactions (newest first) up to `max_seq`.
pub(super) type CompactionRows = (Option<String>, Vec<(i64, Option<String>, bool)>);

pub(super) fn load_header(db: &Database, session_id: &str) -> Result<SessionHeader> {
    let header: Option<SessionHeader> = db.with(|c| {
        c.query_row(
            "SELECT session.model, state.epoch_start, state.initial_values \
             FROM session_v2 AS session \
             LEFT JOIN instruction_state AS state ON state.session_id = session.id \
             WHERE session.id = ?",
            [session_id],
            |r| {
                let model_text: Option<String> = r.get(0)?;
                let initial_text: Option<String> = r.get(2)?;
                Ok(SessionHeader {
                    model: model_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .and_then(|v| to_model_ref(&v)),
                    epoch_start: r.get(1)?,
                    initial_values: initial_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok()),
                })
            },
        )
        .optional()
    })?;
    header.ok_or_else(|| Error::NotFound(session_id.to_string()))
}

pub(super) fn load_compaction_rows(
    db: &Database,
    session_id: &str,
    max_seq: Option<i64>,
) -> Result<CompactionRows> {
    Ok(match max_seq {
        None => (None, Vec::new()),
        Some(hi) => {
            let last: Option<String> = db
                .with(|c| {
                    c.query_row(
                        "SELECT json_extract(data, '$.model') FROM session_message \
                         WHERE session_id = ? AND seq <= ? AND type = 'assistant' \
                         ORDER BY seq DESC LIMIT 1",
                        rusqlite::params![session_id, hi],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                })?
                .flatten();
            let comps: Vec<(i64, Option<String>, bool)> = db.with(|c| {
                    let mut s = c.prepare(
                        "SELECT seq, json_extract(data, '$.model'), \
                         coalesce(json_extract(data, '$.native.messages'), json_extract(data, '$.providerContext')) IS NOT NULL \
                         FROM session_message WHERE session_id = ? AND seq <= ? AND type = 'compaction' \
                         AND json_extract(data, '$.status') = 'completed' ORDER BY seq DESC",
                    )?;
                    s.query_map(rusqlite::params![session_id, hi], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })?;
            (last, comps)
        }
    })
}

pub(super) fn decode_model_json(text: &Option<String>) -> Option<ModelRef> {
    text.as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| to_model_ref(&v))
}

/// The rows after the newest compaction bound whose window can be replayed (all rows when none can).
pub(super) fn load_active_rows(
    db: &Database,
    session_id: &str,
    max_seq: Option<i64>,
    bounds: &[Option<i64>],
    can_replay: &dyn Fn(&RowMsg) -> bool,
) -> Result<Vec<(i64, RowMsg)>> {
    let mut active: Vec<(i64, RowMsg)> = Vec::new();
    if let Some(hi) = max_seq {
        for bound in bounds {
            let rows = fetch_rows(db, session_id, *bound, Some(hi))?;
            if bound.is_some() {
                match rows.first() {
                    Some((_, first)) if can_replay(first) => {}
                    _ => continue,
                }
            }
            active = rows;
            break;
        }
    }
    Ok(active)
}
