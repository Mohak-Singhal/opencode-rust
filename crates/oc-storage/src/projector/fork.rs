//! Project session forks and copy their referenced state.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use oc_schema::event::SessionEvent;
use oc_schema::id::message_from_event;
use oc_schema::types::ForkBoundaryType;

use super::{Committing, ProjectError, codemode_repl_fork, fork_title, reserve_seq};

pub(super) fn project_fork(c: &Connection, e: &Committing<'_>, seq: i64) -> anyhow::Result<()> {
    let SessionEvent::Forked {
        session_id,
        parent_id,
        boundary,
        instructions,
        instruction_entries,
    } = e.event
    else {
        unreachable!()
    };
    #[allow(clippy::type_complexity)]
    let parent: Option<(String, Option<String>, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, String)> = c
        .query_row(
            "SELECT project_id, workspace_id, directory, path, title, agent, model, metadata, permission, version FROM session_v2 WHERE id = ?",
            [parent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )
        .optional()?;
    let Some(parent) = parent else {
        return Err(
            ProjectError::Other(format!("Fork parent session not found: {parent_id}")).into(),
        );
    };
    let boundary_seq: Option<i64> = c
        .query_row(
            "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
            params![parent_id, boundary.message_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(boundary_seq) = boundary_seq else {
        return Err(ProjectError::Other(format!(
            "Fork boundary message not found: {}",
            boundary.message_id
        ))
        .into());
    };
    let cmp = match boundary.kind {
        ForkBoundaryType::Before => "<",
        ForkBoundaryType::Through => "<=",
    };
    let copied: Option<i64> = c
        .query_row(
            &format!("SELECT seq FROM session_message WHERE session_id = ? AND seq {cmp} ? ORDER BY seq DESC LIMIT 1"),
            params![parent_id, boundary_seq],
            |r| r.get(0),
        )
        .optional()?;
    let n = c.execute(
        "INSERT INTO session_v2 (id, parent_id, fork_session_id, fork_boundary, project_id, workspace_id, slug, directory, path, title, agent, model, metadata, permission, version, cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write, time_created, time_updated) VALUES (?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 0, 0, 0, 0, ?, ?) ON CONFLICT DO NOTHING",
        params![
            session_id,
            parent_id,
            serde_json::to_string(boundary)?,
            parent.0,
            parent.1,
            crate::session::slug(),
            parent.2,
            parent.3,
            fork_title(parent.4),
            parent.5,
            parent.6,
            parent.7,
            parent.8,
            parent.9,
            e.created as i64,
            e.created as i64
        ],
    )?;
    if n == 0 {
        return Err(ProjectError::SessionAlreadyProjected.into());
    }
    if let Some(entries) = instruction_entries {
        for entry in entries {
            c.execute(
                "INSERT INTO instruction_entry (session_id, key, value, removed, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    session_id,
                    entry.key,
                    entry.value.as_ref().map(|v| v.to_string()),
                    entry.removed,
                    e.created as i64,
                    e.created as i64
                ],
            )?;
        }
    }
    if let Some(copied) = copied {
        let prefix = message_from_event(e.id);
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             SELECT ?1 || '_' || seq, ?2, type, seq, time_created, time_updated, data FROM session_message
             WHERE session_id = ?3 AND seq <= ?4
               AND (type != 'assistant' OR json_extract(data, '$.time.completed') IS NOT NULL)
               AND (type != 'shell' OR json_extract(data, '$.status') != 'running')
               AND (type != 'compaction' OR json_extract(data, '$.status') != 'running')
             ORDER BY seq",
            params![prefix, session_id, parent_id, copied],
        )?;
        fork_keep_ids(c, session_id, parent_id, &prefix)?;
        if e.media {
            fork_externalize(c, session_id)?;
        }
        fork_record_refs(c, session_id)?;
        fork_parts(c, session_id, parent_id, &prefix, copied, e.media)?;
        reserve_seq(c, session_id, copied)?;
        // CodeMode REPL: share the parent's snapshot/blobs when the fork point
        // is at or after the parent's latest persisted cell (leaf-1.2.2).
        codemode_repl_fork(c, parent_id, session_id, copied)?;
    }
    if let Some(values) = instructions {
        // The parent's state through the copied history keeps the fork's
        // prompt identical to the parent's (cache reuse); before the
        // parent's last compaction that state is gone and the newest
        // values supersede every copied notice instead.
        let folded = copied.and_then(|copied_seq| {
            super::instruction_at(c, parent_id, copied_seq)
                .ok()
                .flatten()
        });
        match folded {
            Some((epoch_start, initial, through, current)) => {
                c.execute(
                    "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                    params![
                        session_id,
                        epoch_start,
                        through,
                        Value::Object(initial).to_string(),
                        Value::Object(current).to_string(),
                    ],
                )?;
            }
            None => {
                let start = seq.max(copied.map_or(-1, |c| c + 1));
                let json = Value::Object(values.clone()).to_string();
                c.execute(
                    "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                    params![session_id, start, start, json, json],
                )?;
            }
        }
    }
    Ok(())
}

/// The parent's `session_part` rows of every copied assistant message are copied as part rows of the forked
/// message (same ordinal, type, call ID and times), their inline media moved to `blob` where the fork stores
/// media, and the refs they name recorded for the forked message (2.2.7; the envelopes stay empty).
fn fork_parts(
    c: &Connection,
    session: &str,
    parent: &str,
    prefix: &str,
    copied: i64,
    media: bool,
) -> anyhow::Result<()> {
    #[allow(clippy::type_complexity)]
    let parts: Vec<(i64, i64, String, Option<String>, i64, i64, String)> = {
        let mut s = c.prepare(
            "SELECT m.seq, p.ordinal, p.type, p.call_id, p.time_created, p.time_updated, p.data
             FROM session_part AS p JOIN session_message AS m ON m.id = p.message_id AND m.session_id = p.session_id
             WHERE p.session_id = ?1 AND m.seq <= ?2 AND m.type = 'assistant'
               AND json_extract(m.data, '$.time.completed') IS NOT NULL
             ORDER BY p.message_id ASC, p.ordinal ASC",
        )?;

        s.query_map(params![parent, copied], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut by_message: Vec<(i64, Vec<Value>)> = Vec::new();
    for (seq, ordinal, kind, call_id, created, updated, data) in parts {
        let mut data = data;
        if media {
            let part: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let mut wrapped = serde_json::json!({ "content": [part] });
            let taken = crate::stored::split(&mut wrapped);
            if !taken.is_empty() {
                crate::stored::save(c, &taken)?;
                data = wrapped["content"][0].to_string();
            }
        }
        let message = format!("{prefix}_{seq}");
        c.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![message, session, ordinal, kind, call_id, created, updated, data],
        )?;
        let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        match by_message.last_mut() {
            Some((last, list)) if *last == seq => list.push(value),
            _ => by_message.push((seq, vec![value])),
        }
    }
    for (seq, content) in by_message {
        crate::stored::record_refs(
            c,
            session,
            &format!("{prefix}_{seq}"),
            seq,
            &serde_json::json!({ "content": content }),
        )?;
    }
    Ok(())
}

/// `SessionBlob.externalizeRow` for every copied row (`ForkMedia`): the child stores the parent's inline media
/// as blobs; the parent's rows are never rewritten. (Upstream copies a summary's original data when it
/// re-points its `keepID`; summaries carry no media.)
fn fork_externalize(c: &Connection, session: &str) -> anyhow::Result<()> {
    let rows: Vec<(String, String, String)> = {
        let mut s = c.prepare(
            "SELECT id, type, data FROM session_message WHERE session_id = ? ORDER BY seq",
        )?;

        s.query_map([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, kind, data) in rows {
        if kind == "compaction" {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let taken = crate::stored::split(&mut value);
        if taken.is_empty() {
            continue;
        }
        crate::stored::save(c, &taken)?;
        c.execute(
            "UPDATE session_message SET data = ? WHERE session_id = ? AND id = ?",
            params![value.to_string(), session, id],
        )?;
    }
    Ok(())
}

/// `SessionBlob.recordRefs` for every copied row: the child keeps the blobs its copies name alive.
fn fork_record_refs(c: &Connection, session: &str) -> anyhow::Result<()> {
    if c.query_row("SELECT 1 FROM blob LIMIT 1", [], |_| Ok(()))
        .optional()?
        .is_none()
    {
        return Ok(());
    }
    let rows: Vec<(i64, String, String)> = {
        let mut s = c.prepare("SELECT seq, id, data FROM session_message WHERE session_id = ? AND data LIKE '%\"media:%'")?;

        s.query_map([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (seq, id, data) in rows {
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        crate::stored::record_refs(c, session, &id, seq, &data)?;
    }
    Ok(())
}

/// A summary references the first message it kept (`metadata.keepID`), which the fork copied under a new ID.
fn fork_keep_ids(c: &Connection, session: &str, parent: &str, prefix: &str) -> anyhow::Result<()> {
    let rows: Vec<(String, String)> = {
        let mut s = c.prepare(
            "SELECT id, json_extract(data, '$.metadata.keepID') FROM session_message
             WHERE session_id = ? AND type = 'compaction' AND json_type(data, '$.metadata.keepID') = 'text'",
        )?;

        s.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, keep) in rows {
        // `Schema.is(SessionMessage.ID)`: anything else is not a message reference.
        if !keep.starts_with("msg_") {
            continue;
        }
        let kept: Option<i64> = c
            .query_row(
                "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
                params![parent, keep],
                |r| r.get(0),
            )
            .optional()?;
        let Some(kept) = kept else { continue };
        c.execute(
            "UPDATE session_message SET data = json_set(data, '$.metadata.keepID', ?) WHERE session_id = ? AND id = ?",
            params![format!("{prefix}_{kept}"), session, id],
        )?;
    }
    Ok(())
}
