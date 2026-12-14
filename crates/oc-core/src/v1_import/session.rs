//! Reading one legacy session and writing it into the current database.

use std::path::Path;

use anyhow::{Context, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{
    GLOBAL_PROJECT, MIGRATION_STATE_KEY, NextSession, Owner, SESSION_JSON_COLUMNS, SessionRow,
    SessionTarget, SourceMessage, SourcePart,
};
use crate::v1_import::js::js_stringify;
use crate::v1_import::transform::transform_session;

/// `storedAbsolutePath` (`database/path.ts`): absolute POSIX, `C:/` or `//server` paths, which can move
/// between operating systems during migration.
pub(super) fn stored_absolute_path(input: &str) -> Option<String> {
    let result = if cfg!(windows) {
        input.replace('\\', "/")
    } else {
        input.to_string()
    };
    let bytes = result.as_bytes();
    let windows = (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'/')
        || result.starts_with("//");
    (result.starts_with('/') || windows).then_some(result)
}

/// `resolveDirectory`: V1 grouped non-git sessions under global; V2 resolves an owner for each directory.
/// Discovery does not persist or announce the project. Any failure keeps the session under global. The
/// lookup runs detached so a filesystem or git call that never returns cannot stall the migration;
/// `None` means it timed out (5 s).
pub(super) fn resolve_directory(directory: &str) -> Option<Option<Owner>> {
    let directory = directory.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let owner = (|| -> Option<Owner> {
            if directory.is_empty() {
                return None;
            }
            let absolute = oc_config::discovery::absolute(Path::new(&directory));
            let normalized = oc_util::fs::canonicalize(absolute).ok()?;
            if !normalized.is_dir() {
                return None;
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            let project = runtime.block_on(crate::project::resolve(&normalized));
            let path = normalized
                .strip_prefix(&project.directory)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            Some(Owner {
                id: project.id.clone(),
                canonical: project.canonical.display().to_string(),
                vcs: project.vcs.as_ref().map(|v| v.kind()),
                path,
            })
        })();
        let _ = tx.send(owner);
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
}

pub(super) fn import_session(
    tx: &Connection,
    next: &NextSession,
    target: &SessionTarget,
) -> anyhow::Result<()> {
    let session_id = next.id.as_str();
    let v1_project_id = next.project_id.as_str();
    let now = oc_storage::db::now_ms();
    let state = json!({"phase": "sessions", "cursor": session_id});
    tx.execute(
        "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT (key) DO UPDATE SET value = ?2, time_updated = ?3",
        params![MIGRATION_STATE_KEY, js_stringify(&state), now],
    )?;
    let project_id = if target.projects.contains_key(v1_project_id) {
        v1_project_id
    } else {
        GLOBAL_PROJECT
    };
    if project_id != v1_project_id {
        tracing::warn!(
            session_id,
            project_id = v1_project_id,
            "Reassigned V1 session with missing project"
        );
    }
    if target.directory != next.directory {
        tracing::warn!(session_id, directory = %next.directory, resolved = %target.directory, "Replaced relative V1 session directory");
    }
    if let Some(owner) = target.owner
        && !target.projects.contains_key(&owner.id)
    {
        tx.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated, time_active)
             VALUES (?1, ?2, ?3, '[]', ?4, ?4, ?5) ON CONFLICT DO NOTHING",
            params![owner.id, owner.canonical, owner.vcs, now, next.time_updated],
        )?;
    }
    let project_id = target.owner.map(|o| o.id.as_str()).unwrap_or(project_id);
    let path = match target.owner {
        Some(owner) => Some(owner.path.clone()),
        None => next.path.clone(),
    };
    tx.execute(
        "INSERT OR IGNORE INTO session_v2 (
           id, project_id, workspace_id, parent_id, slug, directory, path, title, version, share_url,
           summary_additions, summary_deletions, summary_files, summary_diffs, metadata, cost,
           tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
           revert, permission, agent, model, time_created, time_updated, time_compacting, time_archived
         )
         SELECT
           id, ?1, workspace_id, parent_id, slug, ?3, ?4, title, version, share_url,
           summary_additions, summary_deletions, summary_files, summary_diffs, metadata, cost,
           tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
           revert, NULL, agent, model, time_created, time_updated, time_compacting, time_archived
         FROM session
         WHERE id = ?2",
        params![project_id, session_id, target.directory, path],
    )?;
    let next = read_session_row(tx, session_id)?
        .ok_or_else(|| anyhow!("Failed to copy V1 session {session_id}"))?;
    let messages = read_source_messages(tx, &next.id)?;
    let parts = read_source_parts(tx, &next.id)?;
    let transformed = transform_session(&next, &messages, &parts).map_err(|e| anyhow!(e))?;
    for w in &transformed.warnings {
        tracing::warn!(
            reason = w.reason,
            session_id = %w.session_id,
            message_id = ?w.message_id,
            part_id = ?w.part_id,
            observed_type = ?w.observed_type,
            "Skipped V1 migration row"
        );
    }
    tx.execute(
        "DELETE FROM session_message WHERE session_id = ?",
        [&next.id],
    )?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )?;
        for m in &transformed.messages {
            insert.execute(params![
                m.id,
                m.session_id,
                m.r#type,
                m.seq,
                m.time_created,
                m.time_updated,
                js_stringify(&m.data)
            ])?;
        }
    }
    let s = &transformed.session;
    tx.execute(
        "UPDATE session_v2 SET agent = ?, model = ?, cost = ?, tokens_input = ?, tokens_output = ?,
           tokens_reasoning = ?, tokens_cache_read = ?, tokens_cache_write = ?, revert = NULL,
           time_compacting = NULL, time_updated = ?
         WHERE id = ?",
        params![
            s.agent,
            s.model.as_ref().map(js_stringify),
            s.cost,
            sql_number(s.tokens_input),
            sql_number(s.tokens_output),
            sql_number(s.tokens_reasoning),
            sql_number(s.tokens_cache_read),
            sql_number(s.tokens_cache_write),
            next.time_updated,
            next.id
        ],
    )?;
    tx.execute(
        "INSERT INTO event_sequence (aggregate_id, seq) VALUES (?1, ?2)
         ON CONFLICT (aggregate_id) DO UPDATE SET seq = ?2, owner_id = NULL",
        params![next.id, transformed.watermark],
    )?;
    Ok(())
}

fn read_source_messages(tx: &Connection, session_id: &str) -> anyhow::Result<Vec<SourceMessage>> {
    Ok({
        let mut s =
            tx.prepare("SELECT id, session_id, time_created, time_updated, data FROM message WHERE session_id = ?")?;

        s.query_map([session_id], |r| {
            Ok(SourceMessage {
                id: r.get(0)?,
                session_id: r.get(1)?,
                time_created: r.get(2)?,
                time_updated: r.get(3)?,
                data: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    })
}

fn read_source_parts(tx: &Connection, session_id: &str) -> anyhow::Result<Vec<SourcePart>> {
    Ok({
        let mut s = tx.prepare(
            "SELECT id, message_id, session_id, time_created, time_updated, data FROM part WHERE session_id = ?",
        )?;

        s.query_map([session_id], |r| {
            Ok(SourcePart {
                id: r.get(0)?,
                message_id: r.get(1)?,
                session_id: r.get(2)?,
                time_created: r.get(3)?,
                time_updated: r.get(4)?,
                data: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    })
}

/// How bun:sqlite binds a JS number: safe integers as INTEGER, everything else as REAL.
pub(super) fn sql_number(n: f64) -> rusqlite::types::Value {
    if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        rusqlite::types::Value::Integer(n as i64)
    } else {
        rusqlite::types::Value::Real(n)
    }
}

pub(super) fn read_session_row(tx: &Connection, id: &str) -> anyhow::Result<Option<SessionRow>> {
    let cols = SESSION_JSON_COLUMNS.join(", ");
    let row = tx
        .query_row(
            &format!("SELECT id, agent, time_updated, {cols} FROM session_v2 WHERE id = ?"),
            [id],
            |r| {
                let mut json_cols = Vec::new();
                for i in 0..SESSION_JSON_COLUMNS.len() {
                    json_cols.push(r.get::<_, Option<String>>(3 + i)?);
                }
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    json_cols,
                ))
            },
        )
        .optional()?;
    let Some((id, agent, time_updated, json_cols)) = row else {
        return Ok(None);
    };
    // Drizzle decodes every JSON column of the selected row; a malformed one fails the session.
    let mut model = None;
    for (name, raw) in SESSION_JSON_COLUMNS.iter().zip(json_cols) {
        if let Some(raw) = raw {
            let v: Value = serde_json::from_str(&raw)
                .with_context(|| format!("JSON Parse error in session_v2.{name}"))?;
            if *name == "model" {
                model = Some(v);
            }
        }
    }
    Ok(Some(SessionRow {
        id,
        agent,
        model,
        time_updated,
    }))
}
