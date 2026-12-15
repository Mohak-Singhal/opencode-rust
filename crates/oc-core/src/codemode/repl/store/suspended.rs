//! Suspended-run rows and orphan-blob deletion (extracted from
//! `repl/store.rs`; re-exported at `store::`).

use rusqlite::{Connection, OptionalExtension, params};

use oc_storage::Database;

use super::SuspendedRun;

pub(in super::super) fn suspended_run_db(
    db: &Database,
    session_id: &str,
    run_id: &str,
) -> Option<SuspendedRun> {
    db.with(|c| {
        c.query_row(
            "SELECT session_id, run_id, snapshot, mode_key, build FROM codemode_repl_suspended_run WHERE session_id = ?1 AND run_id = ?2",
            params![session_id, run_id],
            |r| Ok(SuspendedRun {
                session_id: r.get(0)?,
                run_id: r.get(1)?,
                snapshot: r.get(2)?,
                mode_key: r.get(3)?,
                build: r.get(4)?,
            }),
        ).optional()
    }).ok().flatten()
}

pub(in super::super) fn suspended_runs_for_session_db(
    db: &Database,
    session_id: &str,
) -> Vec<SuspendedRun> {
    db.with(|c| {
        let mut statement = c.prepare(
            "SELECT session_id, run_id, snapshot, mode_key, build FROM codemode_repl_suspended_run WHERE session_id = ?1",
        )?;
        statement.query_map(params![session_id], |r| Ok(SuspendedRun {
            session_id: r.get(0)?, run_id: r.get(1)?, snapshot: r.get(2)?, mode_key: r.get(3)?, build: r.get(4)?,
        }))?.collect::<Result<Vec<_>, _>>()
    }).unwrap_or_default()
}

// Only the Bun-backend suspend path writes suspended runs; kept in other builds for symmetry.
#[cfg_attr(
    not(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]
pub(in super::super) fn save_suspended_runs_in_tx(
    conn: &Connection,
    session_id: &str,
    run_ids: &[String],
    snapshot: &[u8],
    mode_key: &str,
    build: &str,
    now: i64,
) -> Result<(), String> {
    for run_id in run_ids {
        conn.execute(
            "INSERT INTO codemode_repl_suspended_run (session_id, run_id, snapshot, mode_key, build, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(session_id, run_id) DO UPDATE SET snapshot = excluded.snapshot, mode_key = excluded.mode_key, build = excluded.build, time_updated = excluded.time_updated",
            params![session_id, run_id, snapshot, mode_key, build, now],
        ).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(in super::super) fn delete_suspended_run_in_tx(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM codemode_repl_suspended_run WHERE session_id = ?1 AND run_id = ?2",
        params![session_id, run_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(in super::super) fn delete_suspended_session_in_tx(
    conn: &Connection,
    session_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM codemode_repl_suspended_run WHERE session_id = ?1",
        params![session_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(in super::super) fn delete_orphan_blobs(
    conn: &Connection,
    hashes: &[String],
) -> Result<(), String> {
    for hash in hashes {
        conn.execute(
            "DELETE FROM codemode_repl_blob WHERE hash = ?1 AND NOT EXISTS (SELECT 1 FROM codemode_repl_blob_ref WHERE hash = ?1)",
            params![hash],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}
