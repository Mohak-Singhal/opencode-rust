//! Assistant part rows: encode/externalize and append/update/replace
//! (extracted from `projector/messages.rs`; behavior-neutral relocation).

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use oc_schema::Message;
use oc_schema::message::AssistantContent;

use super::{Committing, PartMatch, decode_part_row, with_assistant};
use crate::db::now_ms;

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
pub(in super::super) fn append_part(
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
pub(in super::super) fn update_part(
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
pub(in super::super) fn replace_parts(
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
