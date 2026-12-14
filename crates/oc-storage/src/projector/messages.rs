//! Store and update projected messages and assistant parts.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::message::{Assistant, AssistantContent, Compaction};
use oc_schema::types::Metadata;

use super::Committing;
use crate::db::now_ms;

pub(super) fn insert_message(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    seq: i64,
    m: &Message,
) -> rusqlite::Result<()> {
    insert_message_with(c, session, seq, m, &[], e.media, e.created as i64)
}

/// `insertMessage`: the row (with `refs`, the user files a payload kept as refs, put back), its inline media
/// externalized where the flag is on, then the refs it names recorded. An assistant message's content goes to
/// `session_part` rows (ordinals from 0) and the row keeps an empty `content` envelope (2.2.7).
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_message_with(
    c: &Connection,
    session: &str,
    seq: i64,
    m: &Message,
    refs: &[(usize, String)],
    media: bool,
    event_created: i64,
) -> rusqlite::Result<()> {
    let mut data = m.to_row_data();
    if !refs.is_empty() || media {
        let mut value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        crate::stored::restore_refs(&mut value, refs);
        if media {
            let taken = crate::stored::externalize(m.kind(), &mut value);
            crate::stored::save(c, &taken)?;
        }
        data = value.to_string();
    }
    let mut row_data = data.clone();
    let mut parts: Vec<Value> = Vec::new();
    if matches!(m, Message::Assistant(_)) {
        let mut row = crate::stored::parse_object(&data);
        if let Some(Value::Array(content)) = row.get("content")
            && !content.is_empty()
        {
            parts = content.clone();
            row.insert("content".into(), Value::Array(vec![]));
            row_data = Value::Object(row).to_string();
        }
    }
    c.execute(
        "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![m.id(), session, m.kind(), seq, m.created() as i64, now_ms(), row_data],
    )?;
    crate::stored::insert_parts(
        c,
        session,
        m.id(),
        m.created() as i64,
        event_created,
        &parts,
    )?;
    if data.contains("\"media:") {
        let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        crate::stored::record_refs(c, session, m.id(), seq, &value)?;
    }
    Ok(())
}

/// `updateMessage`: a message whose parts a newer release moved to `session_part` keeps an empty
/// `content` envelope in its row and has the parts written there; others are written inline. A
/// content rewrite also syncs the blob refs the message names.
fn update_message(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    m: &Message,
) -> rusqlite::Result<()> {
    let mut data = m.to_row_data();
    // `externalize`: tool `data:` files of an assistant message go to `blob` where the flag is on.
    let mut moved = false;
    if e.media && matches!(m, Message::Assistant(_)) && data.contains("data:") {
        let mut value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let taken = crate::stored::externalize(m.kind(), &mut value);
        if !taken.is_empty() {
            crate::stored::save(c, &taken)?;
            data = value.to_string();
            moved = true;
        }
    }
    let mut row: Map<String, Value> = crate::stored::parse_object(&data);
    let parts = match (m, row.contains_key("content")) {
        (Message::Assistant(_), true) => crate::stored::part_rows(c, m.id())?,
        _ => Vec::new(),
    };
    let content = if parts.is_empty() {
        None
    } else {
        let content = row.insert("content".into(), Value::Array(vec![]));
        Some(
            content
                .and_then(|v| {
                    if let Value::Array(a) = v {
                        Some(a)
                    } else {
                        None
                    }
                })
                .unwrap_or_default(),
        )
    };
    let stored = if content.is_some() {
        Value::Object(row.clone()).to_string()
    } else {
        data.clone()
    };
    let seq: Option<i64> = c
        .query_row(
            "UPDATE session_message SET type = ?, time_created = ?, data = ?, time_updated = ? WHERE id = ? AND session_id = ? RETURNING seq",
            params![m.kind(), m.created() as i64, stored, now_ms(), m.id(), session],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seq) = seq else { return Ok(()) };
    if let Some(content) = content {
        crate::stored::write_parts(c, session, m.id(), e.created as i64, &parts, &content)?;
    }
    if matches!(e.event, SessionEvent::MessageContentUpdated { .. }) {
        let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        crate::stored::sync_refs(c, session, m.id(), seq, &value)?;
    } else if moved {
        let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        crate::stored::record_refs(c, session, m.id(), seq, &value)?;
    }
    Ok(())
}

fn decode(id: String, kind: String, data: String) -> Option<Message> {
    Message::from_row(&id, &kind, &data).ok()
}

/// Read one message row for the updater. `parts`: fold the message's `session_part` rows into its `content` first
/// (the `experimental.part_rows` off reads, `withParts`); the part-row path decodes the row as stored, so an
/// assistant's `content` is whatever the row still holds inline. Media refs are kept either way.
pub(super) fn query_message(
    c: &Connection,
    parts: bool,
    sql: &str,
    p: impl rusqlite::Params,
) -> rusqlite::Result<Option<Message>> {
    let row = c
        .query_row(sql, p, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    let Some(row) = row else { return Ok(None) };
    let mut rows = [row];
    if parts {
        crate::stored::with_parts(c, &mut rows)?;
    }
    let [(i, k, d)] = rows;
    Ok(decode(i, k, d))
}

/// `assistantReads.getAssistant` of the path `e` projects with.
pub(super) fn get_assistant(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    id: &str,
) -> rusqlite::Result<Option<Box<Assistant>>> {
    Ok(
        match query_message(
            c,
            !e.part_rows,
            "SELECT id, type, data FROM session_message WHERE id = ? AND session_id = ? AND type = 'assistant'",
            params![id, session],
        )? {
            Some(Message::Assistant(a)) => Some(a),
            _ => None,
        },
    )
}

/// `assistantReads.getCurrentAssistant`: the newest assistant row, when it is still incomplete.
pub(super) fn current_assistant(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
) -> rusqlite::Result<Option<Box<Assistant>>> {
    Ok(
        match query_message(
            c,
            !e.part_rows,
            "SELECT id, type, data FROM session_message WHERE session_id = ? AND type = 'assistant' ORDER BY seq DESC LIMIT 1",
            [session],
        )? {
            Some(Message::Assistant(a)) if a.time.completed.is_none() => Some(a),
            _ => None,
        },
    )
}

pub(super) fn running_compaction(
    c: &Connection,
    session: &str,
) -> rusqlite::Result<Option<Box<Compaction>>> {
    Ok(
        match query_message(
            c,
            false,
            "SELECT id, type, data FROM session_message WHERE session_id = ? AND type = 'compaction' AND json_extract(data, '$.status') = 'running' ORDER BY seq DESC LIMIT 1",
            [session],
        )? {
            Some(Message::Compaction(m)) => Some(m),
            _ => None,
        },
    )
}

/// `updateAssistant` / `updateShell` / `updateCompaction`: with part rows off, the whole message
/// ([`update_message`]); on, only the envelope ([`update_envelope`]).
pub(super) fn update(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    m: &Message,
) -> rusqlite::Result<()> {
    if e.part_rows {
        update_envelope(c, e, session, m)
    } else {
        update_message(c, e, session, m)
    }
}

/// `updateMessage` of the part-row path. Assistant content is written only by the part methods, so an assistant's
/// envelope keeps whatever `content` its row already holds: inline for a legacy row that was never split, `[]` once
/// it was. `time_created` follows the message only on `session.step.started`; no media moves and no refs change.
fn update_envelope(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    m: &Message,
) -> rusqlite::Result<()> {
    let started = matches!(e.event, SessionEvent::StepStarted { .. });
    let (data, assistant) = match m {
        Message::Assistant(a) => {
            let mut envelope = (**a).clone();
            envelope.content = Vec::new();
            (Message::Assistant(Box::new(envelope)).to_row_data(), true)
        }
        _ => (m.to_row_data(), false),
    };
    c.execute(
        "UPDATE session_message SET
           time_created = CASE WHEN ?1 THEN ?2 ELSE time_created END,
           data = CASE WHEN ?3 THEN json_set(?4, '$.content', json(coalesce(data -> '$.content', '[]'))) ELSE ?4 END,
           time_updated = ?5
         WHERE id = ?6 AND session_id = ?7",
        params![started, m.created() as i64, assistant, data, now_ms(), m.id(), session],
    )?;
    Ok(())
}

/// `updateOwnedAssistant`: reads the message, applies `f` and writes it back (`updateAssistant`).
pub(super) fn with_assistant(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    id: &str,
    f: impl FnOnce(&mut Assistant),
) -> rusqlite::Result<()> {
    if let Some(mut a) = get_assistant(c, e, session, id)? {
        f(&mut a);
        update(c, e, session, &Message::Assistant(a))?;
    }
    Ok(())
}

/// Which part `updateAssistantPart` changes: the last one of its type, with this call ID for a tool, and still
/// incomplete for reasoning.
pub(super) enum PartMatch<'a> {
    Text,
    Tool(&'a str),
    IncompleteReasoning,
}

impl PartMatch<'_> {
    fn kind(&self) -> &'static str {
        match self {
            PartMatch::Text => "text",
            PartMatch::Tool(_) => "tool",
            PartMatch::IncompleteReasoning => "reasoning",
        }
    }

    fn matches(&self, part: &AssistantContent) -> bool {
        match (self, part) {
            (PartMatch::Text, AssistantContent::Text { .. }) => true,
            (PartMatch::Tool(call), AssistantContent::Tool { id, .. }) => id == call,
            (PartMatch::IncompleteReasoning, AssistantContent::Reasoning { time, .. }) => {
                time.as_ref().and_then(|t| t.completed).is_none()
            }
            _ => false,
        }
    }
}

/// `encodePart`: a part as its `session_part.data` JSON.
fn encode_part(part: &AssistantContent) -> Value {
    serde_json::to_value(part).expect("part serializes")
}

/// `type` and `call_id` columns of a part row.
fn part_columns(part: &Value) -> (&str, Option<&str>) {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
    (
        kind,
        if kind == "tool" {
            part.get("id").and_then(Value::as_str)
        } else {
            None
        },
    )
}

/// `SessionBlob.externalizePart`: with `experimental.media_blob` on, a tool part's `data:` result files go to `blob`.
/// Returns whether anything moved.
fn externalize_part(
    c: &Connection,
    e: &Committing<'_>,
    part: &mut Value,
) -> rusqlite::Result<bool> {
    if !e.media {
        return Ok(false);
    }
    let mut wrapped = serde_json::json!({ "content": [std::mem::take(part)] });
    let taken = crate::stored::externalize("assistant", &mut wrapped);
    *part = wrapped["content"][0].take();
    if taken.is_empty() {
        return Ok(false);
    }
    crate::stored::save(c, &taken)?;
    Ok(true)
}

fn insert_part_row(
    c: &Connection,
    session: &str,
    message: &str,
    ordinal: i64,
    created: i64,
    updated: i64,
    data: &Value,
) -> rusqlite::Result<()> {
    let (kind, call_id) = part_columns(data);
    c.execute(
        "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![message, session, ordinal, kind, call_id, created, updated, data.to_string()],
    )?;
    Ok(())
}

/// `prepareAssistantParts`, the only place a legacy inline assistant row moves to `session_part`, called right before
/// a part write. With `carry`, the row's inline parts are appended after any part rows it already has (an older build
/// that wrote inline content while part rows existed leaves both shapes on one message, and a downgrade and re-upgrade
/// loses nothing); without, they are dropped, for a write that replaces them all. The row is then rewritten with an
/// empty `content`. Returns the `seq` the message's part refs belong to, `None` when there is no such assistant row.
fn prepare_parts(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    message: &str,
    carry: bool,
) -> anyhow::Result<Option<i64>> {
    let row: Option<(i64, Option<i64>)> = c
        .query_row(
            "SELECT seq, json_array_length(data, '$.content') FROM session_message WHERE id = ? AND session_id = ? AND type = 'assistant'",
            params![message, session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((seq, inline)) = row else {
        return Ok(None);
    };
    if inline.unwrap_or(0) > 0 {
        let (created, data): (i64, String) = c.query_row(
            "SELECT time_created, data FROM session_message WHERE id = ?",
            [message],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let Message::Assistant(mut a) = Message::from_row(message, "assistant", &data)? else {
            unreachable!()
        };
        if carry {
            let last: Option<i64> = c.query_row(
                "SELECT max(ordinal) FROM session_part WHERE message_id = ?",
                [message],
                |r| r.get(0),
            )?;
            let first = last.unwrap_or(-1) + 1;
            for (index, part) in a.content.iter().enumerate() {
                insert_part_row(
                    c,
                    session,
                    message,
                    first + index as i64,
                    created,
                    e.created as i64,
                    &encode_part(part),
                )?;
            }
        }
        a.content = Vec::new();
        c.execute(
            "UPDATE session_message SET data = ?, time_updated = ? WHERE id = ? AND session_id = ?",
            params![
                Message::Assistant(a).to_row_data(),
                now_ms(),
                message,
                session
            ],
        )?;
    }
    Ok(Some(seq))
}

/// `appendAssistantPart`: with part rows off, the part is pushed onto the whole message; on, it is a new
/// `session_part` row after the message's last ordinal.
pub(super) fn append_part(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    message: &str,
    part: AssistantContent,
) -> anyhow::Result<()> {
    if !e.part_rows {
        with_assistant(c, e, session, message, |a| a.content.push(part))?;
        return Ok(());
    }
    let Some(seq) = prepare_parts(c, e, session, message, true)? else {
        return Ok(());
    };
    let mut data = encode_part(&part);
    externalize_part(c, e, &mut data)?;
    let next: i64 = c.query_row(
        "SELECT coalesce(max(ordinal) + 1, 0) FROM session_part WHERE message_id = ?",
        [message],
        |r| r.get(0),
    )?;
    insert_part_row(
        c,
        session,
        message,
        next,
        e.created as i64,
        e.created as i64,
        &data,
    )?;
    crate::stored::record_refs(
        c,
        session,
        message,
        seq,
        &serde_json::json!({ "content": [data] }),
    )?;
    Ok(())
}

/// `updateAssistantPart`: applies `recipe` to the last part `m` matches. With part rows off the whole message is
/// rewritten; on, only that part's row, and only when `recipe` changed it (it returns whether it did).
pub(super) fn update_part(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    message: &str,
    m: PartMatch<'_>,
    recipe: impl FnOnce(&mut AssistantContent) -> bool,
) -> anyhow::Result<()> {
    if !e.part_rows {
        with_assistant(c, e, session, message, |a| {
            if let Some(part) = a.content.iter_mut().rev().find(|p| m.matches(p)) {
                recipe(part);
            }
        })?;
        return Ok(());
    }
    let Some(seq) = prepare_parts(c, e, session, message, true)? else {
        return Ok(());
    };
    let mut sql = "SELECT ordinal, type, data FROM session_part WHERE message_id = ? AND session_id = ? AND type = ?".to_string();
    let mut args: Vec<rusqlite::types::Value> = vec![
        message.to_string().into(),
        session.to_string().into(),
        m.kind().to_string().into(),
    ];
    match &m {
        PartMatch::Tool(call) => {
            sql.push_str(" AND call_id = ?");
            args.push(call.to_string().into());
        }
        PartMatch::IncompleteReasoning => {
            sql.push_str(" AND json_extract(data, '$.time.completed') IS NULL")
        }
        PartMatch::Text => {}
    }
    sql.push_str(" ORDER BY ordinal DESC LIMIT 1");
    let row: Option<(i64, String, String)> = c
        .query_row(&sql, rusqlite::params_from_iter(args), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((ordinal, kind, data)) = row else {
        return Ok(());
    };
    let mut part = decode_part_row(&kind, &data)?;
    if !recipe(&mut part) {
        return Ok(());
    }
    let mut data = encode_part(&part);
    let moved = externalize_part(c, e, &mut data)?;
    c.execute(
        "UPDATE session_part SET data = ?, time_updated = ? WHERE message_id = ? AND ordinal = ?",
        params![data.to_string(), e.created as i64, message, ordinal],
    )?;
    if moved {
        crate::stored::record_refs(
            c,
            session,
            message,
            seq,
            &serde_json::json!({ "content": [data] }),
        )?;
    }
    Ok(())
}

/// `replaceAssistantParts`: the message's whole content. With part rows on, its part rows are deleted and the parts
/// written from ordinal 0 (inline media moved to `blob` where the flag is on), and refs the new parts no longer name
/// are released.
pub(super) fn replace_parts(
    c: &Connection,
    e: &Committing<'_>,
    session: &str,
    message: &str,
    parts: &[AssistantContent],
) -> anyhow::Result<()> {
    if !e.part_rows {
        with_assistant(c, e, session, message, |a| a.content = parts.to_vec())?;
        return Ok(());
    }
    let Some(seq) = prepare_parts(c, e, session, message, false)? else {
        return Ok(());
    };
    c.execute("DELETE FROM session_part WHERE message_id = ?", [message])?;
    let mut content = Vec::with_capacity(parts.len());
    for part in parts {
        let mut data = encode_part(part);
        externalize_part(c, e, &mut data)?;
        content.push(data);
    }
    for (ordinal, data) in content.iter().enumerate() {
        insert_part_row(
            c,
            session,
            message,
            ordinal as i64,
            e.created as i64,
            e.created as i64,
            data,
        )?;
    }
    crate::stored::sync_refs(
        c,
        session,
        message,
        seq,
        &serde_json::json!({ "content": content }),
    )?;
    Ok(())
}

/// `decodePartRowSync`: a part row's data with its `type` column, upgraded from older shapes.
fn decode_part_row(kind: &str, data: &str) -> anyhow::Result<AssistantContent> {
    let mut value: Map<String, Value> = serde_json::from_str(data)?;
    value.insert("type".into(), Value::String(kind.to_string()));
    Ok(serde_json::from_value(oc_schema::legacy::part(
        Value::Object(value),
    ))?)
}

/// A result event's native data merges into the tool's call data (result keys win).
pub(super) fn merge_native(target: &mut Option<Box<Metadata>>, result: &Option<Metadata>) {
    if let Some(result) = result {
        target
            .get_or_insert_with(|| Box::new(Map::new()))
            .extend(result.clone());
    }
}

pub(super) fn terminal_snapshot(
    a: &mut Assistant,
    snapshot: &Option<String>,
    files: &Option<Vec<String>>,
) {
    if snapshot.is_some() || files.is_some() {
        let mut s = a.snapshot.clone().unwrap_or_default();
        s.end = snapshot.clone();
        s.files = files.clone();
        a.snapshot = Some(s);
    }
}
