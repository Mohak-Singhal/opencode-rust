//! Manage persisted REPL snapshots during session lifecycle changes.

use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn codemode_repl_delete_session(c: &Connection, session_id: &str) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM codemode_repl_session WHERE session_id = ?1",
        params![session_id],
    )?;
    let mut released: Vec<String> = Vec::new();
    {
        let mut stmt =
            c.prepare("SELECT hash FROM codemode_repl_blob_ref WHERE session_id = ?1")?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        for row in rows {
            released.push(row?);
        }
    }
    c.execute(
        "DELETE FROM codemode_repl_blob_ref WHERE session_id = ?1",
        params![session_id],
    )?;
    codemode_repl_delete_orphans(c, &released)?;
    Ok(())
}

pub(super) fn codemode_repl_release_from(
    c: &Connection,
    session_id: &str,
    seq: i64,
) -> anyhow::Result<()> {
    let visible: Option<i64> = c
        .query_row(
            "SELECT visible_seq FROM codemode_repl_session WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(visible) = visible
        && visible >= seq
    {
        codemode_repl_delete_session(c, session_id)?;
    }
    Ok(())
}

/// `(visible_seq, root_blob, bytes, metadata, time_updated)`.
type CodemodeReplRow = (i64, Vec<u8>, i64, Option<String>, i64);

pub(super) fn codemode_repl_fork(
    c: &Connection,
    source_id: &str,
    target_id: &str,
    through_seq: i64,
) -> anyhow::Result<()> {
    let row: Option<CodemodeReplRow> = c
        .query_row(
            "SELECT visible_seq, root_blob, bytes, metadata, time_updated FROM codemode_repl_session WHERE session_id = ?1",
            params![source_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((visible_seq, root_blob, bytes, metadata, time_updated)) = row else {
        return Ok(());
    };
    if visible_seq > through_seq {
        return Ok(());
    }
    c.execute(
        "INSERT INTO codemode_repl_session (session_id, visible_seq, root_blob, bytes, metadata, time_updated) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(session_id) DO UPDATE SET visible_seq = excluded.visible_seq, \
           root_blob = excluded.root_blob, bytes = excluded.bytes, \
           metadata = excluded.metadata, time_updated = excluded.time_updated",
        params![target_id, visible_seq, root_blob, bytes, metadata, time_updated],
    )?;
    c.execute(
        "INSERT INTO codemode_repl_blob_ref (session_id, hash) \
         SELECT ?1, hash FROM codemode_repl_blob_ref WHERE session_id = ?2 \
         ON CONFLICT DO NOTHING",
        params![target_id, source_id],
    )?;
    Ok(())
}

fn codemode_repl_delete_orphans(c: &Connection, hashes: &[String]) -> anyhow::Result<()> {
    for hash in hashes {
        c.execute(
            "DELETE FROM codemode_repl_blob WHERE hash = ?1 AND NOT EXISTS (SELECT 1 FROM codemode_repl_blob_ref WHERE hash = ?1)",
            params![hash],
        )?;
    }
    Ok(())
}
