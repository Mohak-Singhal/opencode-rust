//! Recording blob refs and releasing them when messages go.

use std::collections::HashSet;

use rusqlite::{Connection, params, params_from_iter};
use serde_json::Value;

use super::{BATCH, any_rows, hashes_of, placeholders};

/// `recordRefs`: records that a message (or pending inbox row) at `seq` references each blob its
/// stored data names. A ref whose blob is already gone keeps nothing alive.
pub fn record_refs(
    c: &Connection,
    session: &str,
    message: &str,
    seq: i64,
    data: &Value,
) -> rusqlite::Result<()> {
    record_hashes(c, session, message, seq, &hashes_of(data))
}

pub(super) fn record_hashes(
    c: &Connection,
    session: &str,
    message: &str,
    seq: i64,
    hashes: &HashSet<String>,
) -> rusqlite::Result<()> {
    if hashes.is_empty() {
        return Ok(());
    }
    let list: Vec<&String> = hashes.iter().collect();
    let found: Vec<String> = {
        let mut s = c.prepare(&format!(
            "SELECT hash FROM blob WHERE hash IN ({})",
            placeholders(list.len())
        ))?;

        s.query_map(params_from_iter(list.iter()), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for hash in found {
        c.execute(
            "INSERT INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, ?, ?, ?) ON CONFLICT (session_id, message_id, hash) DO UPDATE SET seq = ?",
            params![session, message, hash, seq, seq],
        )?;
    }
    Ok(())
}

/// `syncRefs`: records the refs a rewritten message names and releases the ones it no longer does.
pub fn sync_refs(
    c: &Connection,
    session: &str,
    message: &str,
    seq: i64,
    data: &Value,
) -> rusqlite::Result<()> {
    let present = hashes_of(data);
    record_hashes(c, session, message, seq, &present)?;
    let mut args: Vec<rusqlite::types::Value> =
        vec![session.to_string().into(), message.to_string().into()];
    let mut sql = "session_id = ? AND message_id = ?".to_string();
    if !present.is_empty() {
        sql.push_str(&format!(
            " AND hash NOT IN ({})",
            placeholders(present.len())
        ));
        args.extend(present.into_iter().map(rusqlite::types::Value::Text));
    }
    release(c, &sql, args)
}

/// Deletes the matching refs, then every blob among theirs that no ref names anymore.
fn release(
    c: &Connection,
    filter: &str,
    args: Vec<rusqlite::types::Value>,
) -> rusqlite::Result<()> {
    if !any_rows(c, "blob_ref")? {
        return Ok(());
    }
    let released: Vec<String> = {
        let mut s = c.prepare(&format!(
            "DELETE FROM blob_ref WHERE {filter} RETURNING hash"
        ))?;

        s.query_map(params_from_iter(args), |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
    };
    let mut seen = HashSet::new();
    let hashes: Vec<String> = released
        .into_iter()
        .filter(|h| seen.insert(h.clone()))
        .collect();
    for chunk in hashes.chunks(BATCH) {
        c.execute(
            &format!(
                "DELETE FROM blob WHERE hash IN ({}) AND NOT EXISTS (SELECT 1 FROM blob_ref WHERE blob_ref.hash = blob.hash)",
                placeholders(chunk.len())
            ),
            params_from_iter(chunk.iter()),
        )?;
    }
    Ok(())
}

/// `releaseMessage`: the blobs a removed message or cancelled inbox row referenced.
pub fn release_message(c: &Connection, session: &str, message: &str) -> rusqlite::Result<()> {
    release(
        c,
        "session_id = ? AND message_id = ?",
        vec![session.to_string().into(), message.to_string().into()],
    )
}

/// `releaseFrom`: the blobs referenced at or after `seq`, for a revert.
pub fn release_from(c: &Connection, session: &str, seq: i64) -> rusqlite::Result<()> {
    release(
        c,
        "session_id = ? AND seq >= ?",
        vec![session.to_string().into(), seq.into()],
    )
}

/// `releaseSession`: every blob a deleted session referenced.
pub fn release_session(c: &Connection, session: &str) -> rusqlite::Result<()> {
    release(c, "session_id = ?", vec![session.to_string().into()])
}
