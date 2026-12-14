//! Importing sessions from a `next` database.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::anyhow;
use oc_storage::Database;
use rusqlite::{Connection, OptionalExtension, params};

use super::GLOBAL_PROJECT;
use crate::v1_import::js::js_f64;

// ---------------------------------------------------------------------------------------------------------------
// opencode-next.db (pre-split V2 database)
// ---------------------------------------------------------------------------------------------------------------

pub(super) enum Strategy {
    Required,
    Nullable,
    Fallback(&'static str),
}

pub(super) const NEXT_PROJECT_COLUMNS: [(&str, Strategy); 12] = [
    ("id", Strategy::Required),
    ("worktree", Strategy::Required),
    ("vcs", Strategy::Nullable),
    ("name", Strategy::Nullable),
    ("icon_url", Strategy::Nullable),
    ("icon_url_override", Strategy::Fallback("icon_url")),
    ("icon_color", Strategy::Nullable),
    ("time_created", Strategy::Required),
    ("time_updated", Strategy::Required),
    ("time_initialized", Strategy::Nullable),
    ("sandboxes", Strategy::Required),
    ("commands", Strategy::Nullable),
];

pub(super) const NEXT_SESSION_COLUMNS: [(&str, Strategy); 32] = [
    ("id", Strategy::Required),
    ("project_id", Strategy::Required),
    ("workspace_id", Strategy::Nullable),
    ("parent_id", Strategy::Nullable),
    ("fork_session_id", Strategy::Nullable),
    ("fork_boundary", Strategy::Nullable),
    ("slug", Strategy::Required),
    ("directory", Strategy::Required),
    ("path", Strategy::Nullable),
    ("title", Strategy::Nullable),
    ("version", Strategy::Required),
    ("share_url", Strategy::Nullable),
    ("summary_additions", Strategy::Nullable),
    ("summary_deletions", Strategy::Nullable),
    ("summary_files", Strategy::Nullable),
    ("summary_diffs", Strategy::Nullable),
    ("metadata", Strategy::Nullable),
    ("cost", Strategy::Required),
    ("tokens_input", Strategy::Required),
    ("tokens_output", Strategy::Required),
    ("tokens_reasoning", Strategy::Required),
    ("tokens_cache_read", Strategy::Required),
    ("tokens_cache_write", Strategy::Required),
    ("revert", Strategy::Nullable),
    ("permission", Strategy::Nullable),
    ("agent", Strategy::Nullable),
    ("model", Strategy::Nullable),
    ("time_created", Strategy::Required),
    ("time_updated", Strategy::Required),
    ("time_compacting", Strategy::Nullable),
    ("time_archived", Strategy::Nullable),
    ("time_suspended", Strategy::Nullable),
];

pub(super) type SqlRow = Vec<rusqlite::types::Value>;

pub(super) fn open_next(path: &Path) -> anyhow::Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(super) fn is_next_database(c: &Connection) -> anyhow::Result<bool> {
    let mut s = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let tables = s
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(tables.contains("project")
        && tables.contains("session")
        && tables.contains("session_message"))
}

pub(super) fn count_next_sessions(path: Option<&Path>) -> anyhow::Result<u64> {
    let Some(path) = path.filter(|p| p.exists()) else {
        return Ok(0);
    };
    let c = open_next(path)?;
    if !is_next_database(&c)? {
        return Ok(0);
    }
    Ok(c.query_row("SELECT COUNT(*) FROM session", [], |r| r.get::<_, i64>(0))? as u64)
}

pub(super) fn select_next_rows(
    c: &Connection,
    table: &str,
    definition: &[(&str, Strategy)],
) -> anyhow::Result<Vec<SqlRow>> {
    let columns: HashSet<String> = {
        let mut s = c.prepare("SELECT name FROM pragma_table_info(?)")?;

        s.query_map([table], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?
    };
    let missing: Vec<&str> = definition
        .iter()
        .filter(|(col, strategy)| matches!(strategy, Strategy::Required) && !columns.contains(*col))
        .map(|(col, _)| *col)
        .collect();
    if !missing.is_empty() {
        return Err(anyhow!(
            "Incompatible opencode-next.db: {table} is missing required columns: {}",
            missing.join(", ")
        ));
    }
    let projection: Vec<String> = definition
        .iter()
        .map(|(col, strategy)| {
            if columns.contains(*col) {
                return format!("\"{col}\"");
            }
            if let Strategy::Fallback(fallback) = strategy
                && columns.contains(*fallback)
            {
                return format!("\"{fallback}\" AS \"{col}\"");
            }
            format!("NULL AS \"{col}\"")
        })
        .collect();
    let order = if table == "session" {
        " ORDER BY \"id\" DESC"
    } else {
        ""
    };
    let mut s = c.prepare(&format!(
        "SELECT {} FROM \"{table}\"{order}",
        projection.join(", ")
    ))?;
    let n = definition.len();
    let rows = s
        .query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect::<rusqlite::Result<SqlRow>>()
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(super) fn text_of(v: &rusqlite::types::Value) -> String {
    match v {
        rusqlite::types::Value::Text(s) => s.clone(),
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => js_f64(*f),
        _ => String::new(),
    }
}

pub(super) fn import_next_database(
    db: &Database,
    path: Option<&Path>,
    on_progress: &mut dyn FnMut(u64),
) -> anyhow::Result<()> {
    let Some(path) = path.filter(|p| p.exists()) else {
        return Ok(());
    };
    let source = open_next(path)?;
    if !is_next_database(&source)? {
        tracing::warn!(path = %path.display(), "Skipped incompatible opencode-next.db");
        return Ok(());
    }
    source.execute_batch("BEGIN")?;
    let result = (|| -> anyhow::Result<()> {
        let projects: HashMap<String, SqlRow> =
            select_next_rows(&source, "project", &NEXT_PROJECT_COLUMNS)?
                .into_iter()
                .map(|p| (text_of(&p[0]), p))
                .collect();
        let sessions = select_next_rows(&source, "session", &NEXT_SESSION_COLUMNS)?;
        for (index, session) in sessions.iter().enumerate() {
            let session_id = text_of(&session[0]);
            let project_id = text_of(&session[1]);
            let project = projects.get(&project_id);
            if project.is_none() {
                tracing::warn!(
                    session_id,
                    project_id,
                    "Reassigned previous V2 session with missing project"
                );
            }
            let messages: Vec<SqlRow> = {
                let mut s = source.prepare(
                    "SELECT id, session_id, type, seq, time_created, time_updated, data FROM session_message WHERE session_id = ? ORDER BY seq",
                )?;

                s.query_map([&session_id], |r| {
                    (0..7)
                        .map(|i| r.get::<_, rusqlite::types::Value>(i))
                        .collect::<rusqlite::Result<SqlRow>>()
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            db.transaction(|tx| {
                if let Some(p) = project {
                    // time_active = time_updated
                    tx.execute(
                        "INSERT OR IGNORE INTO project (
                           id, worktree, vcs, name, icon_url, icon_url_override, icon_color,
                           time_created, time_updated, time_initialized, time_active, sandboxes, commands
                         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        params![p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9], p[8], p[10], p[11]],
                    )?;
                }
                let existing = tx
                    .query_row("SELECT id FROM session_v2 WHERE id = ?", [&session_id], |r| r.get::<_, String>(0))
                    .optional()?;
                if existing.is_some() {
                    return Ok(());
                }
                let mut values: SqlRow = session.clone();
                if project.is_none() {
                    values[1] = rusqlite::types::Value::Text(GLOBAL_PROJECT.into());
                }
                let cols = NEXT_SESSION_COLUMNS.iter().map(|(c, _)| *c).collect::<Vec<_>>().join(", ");
                let marks = vec!["?"; NEXT_SESSION_COLUMNS.len()].join(", ");
                tx.execute(
                    &format!("INSERT INTO session_v2 ({cols}) VALUES ({marks})"),
                    rusqlite::params_from_iter(values.iter()),
                )?;
                let mut insert = tx.prepare(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )?;
                for m in &messages {
                    insert.execute(rusqlite::params_from_iter(m.iter()))?;
                }
                let last_seq: i64 = match messages.last().map(|m| &m[3]) {
                    Some(rusqlite::types::Value::Integer(i)) => *i,
                    Some(rusqlite::types::Value::Real(f)) => *f as i64,
                    _ => -1,
                };
                tx.execute(
                    "INSERT INTO event_sequence (aggregate_id, seq) VALUES (?1, ?2)
                     ON CONFLICT (aggregate_id) DO UPDATE SET seq = ?2, owner_id = NULL",
                    params![session_id, last_seq],
                )?;
                Ok(())
            })?;
            on_progress(index as u64 + 1);
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            source.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(e) => {
            let _ = source.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}
