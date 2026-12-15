//! Persisted REPL sessions: the tracked session store, row load/save, orphan blobs, and warm handles.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::Mutex;

use oc_codemode::codemode::{CodeMode, ExecutionBackend};
use oc_codemode::repl::{ReplSessionHandle, SessionStore};
use oc_storage::Database;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as Json, json};

use super::entry::Entry;
use super::{WarmHandle, compress, decompress};
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use oc_codemode::repl::BunReplSession;

// ---------------------------------------------------------------------------
// Tracked store (staged writes flushed inside the save transaction)
// ---------------------------------------------------------------------------

pub(super) struct TrackedInner {
    pub(super) pending: HashMap<String, (usize, Vec<u8>)>,
    pub(super) committed: Option<HashSet<String>>,
}

/// [`SessionStore`] staging writes in memory; the core flushes them inside the
/// snapshot-save transaction so cancelled cells never strand orphan blobs
/// (upstream `makeStore`).
pub struct TrackedStore {
    pub(super) db: Database,
    pub(super) inner: Mutex<TrackedInner>,
}

impl TrackedStore {
    pub fn new(db: Database, committed: Option<HashSet<String>>) -> TrackedStore {
        TrackedStore {
            db,
            inner: Mutex::new(TrackedInner {
                pending: HashMap::new(),
                committed,
            }),
        }
    }

    pub(super) fn staged_live(&self, live: &HashSet<String>) -> Vec<(String, usize, Vec<u8>)> {
        self.inner
            .lock()
            .pending
            .iter()
            .filter(|(hash, _)| live.contains(*hash))
            .map(|(h, (n, d))| (h.clone(), *n, d.clone()))
            .collect()
    }

    pub(super) fn finish_commit(&self, keys: HashSet<String>) {
        let mut inner = self.inner.lock();
        inner.pending.clear();
        inner.committed = Some(keys);
    }
}

impl SessionStore for TrackedStore {
    fn put(&self, bytes: &[u8]) -> String {
        let hash = oc_codemode::repl::repl_hash(bytes);
        let mut inner = self.inner.lock();
        if inner.pending.contains_key(&hash) {
            return hash;
        }
        if inner
            .committed
            .as_ref()
            .is_some_and(|keys| keys.contains(&hash))
        {
            return hash;
        }
        inner
            .pending
            .insert(hash.clone(), (bytes.len(), compress(bytes)));
        hash
    }

    fn get(&self, hash: &str) -> Result<Vec<u8>, String> {
        {
            let inner = self.inner.lock();
            if let Some((_, data)) = inner.pending.get(hash) {
                return decompress(data);
            }
        }
        let row = self
            .db
            .with(|c| {
                c.query_row(
                    "SELECT data FROM codemode_repl_blob WHERE hash = ?1",
                    params![hash],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?;
        match row {
            Some(data) => decompress(&data),
            None => Err(format!("Missing REPL blob {hash}.")),
        }
    }
}

// ---------------------------------------------------------------------------
// SQL (final schema: metadata{mode,build}; no mode_key/binding_names)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub visible_seq: i64,
    pub root_blob: Vec<u8>,
    pub bytes: i64,
    pub mode: Option<String>,
    pub build: Option<String>,
    pub time_updated: i64,
}

pub(super) fn load_row(conn: &Connection, session_id: &str) -> Result<Option<SessionRow>, String> {
    conn.query_row(
        "SELECT visible_seq, root_blob, bytes, metadata, time_updated FROM codemode_repl_session WHERE session_id = ?1",
        params![session_id],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        },
    )
    .optional()
    .map(|row| {
        row.map(|(visible_seq, root_blob, bytes, metadata, time_updated)| {
            let (mode, build) = metadata
                .as_deref()
                .and_then(|text| serde_json::from_str::<Json>(text).ok())
                .map(|v| {
                    (
                        v.get("mode").and_then(|m| m.as_str()).map(String::from),
                        v.get("build").and_then(|b| b.as_str()).map(String::from),
                    )
                })
                .unwrap_or((None, None));
            SessionRow {
                visible_seq,
                root_blob,
                bytes,
                mode,
                build,
                time_updated,
            }
        })
    })
    .map_err(|e| e.to_string())
}

pub(super) fn load_row_db(db: &Database, session_id: &str) -> Option<SessionRow> {
    db.with(|c| {
        load_row(c, session_id)
            .map_err(|e| {
                rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(e)))
            })
            .map(Some)
    })
    .ok()
    .flatten()
    .flatten()
}

/// Durable continuation snapshot for a live Bun Code Mode cell. The snapshot contains the in-flight
/// psychoscript run(s); one row per run ID lets restart replay each original execute call independently.
#[derive(Clone, Debug)]
pub struct SuspendedRun {
    pub session_id: String,
    pub run_id: String,
    pub snapshot: Vec<u8>,
    pub mode_key: String,
    pub build: String,
}

#[derive(Clone, Debug)]
pub struct RunContext {
    pub session_id: String,
    pub run_id: String,
    pub tool_call_id: String,
    pub message_id: String,
    pub code: String,
}

pub(super) fn run_context_db(db: &Database, session_id: &str, run_id: &str) -> Option<RunContext> {
    db.with(|c| {
        c.query_row(
            "SELECT session_id, run_id, tool_call_id, message_id, code FROM codemode_repl_run_context WHERE session_id = ?1 AND run_id = ?2",
            params![session_id, run_id],
            |r| Ok(RunContext { session_id: r.get(0)?, run_id: r.get(1)?, tool_call_id: r.get(2)?, message_id: r.get(3)?, code: r.get(4)? }),
        ).optional()
    }).ok().flatten()
}

pub(super) fn save_run_context_in_tx(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    tool_call_id: &str,
    message_id: &str,
    code: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO codemode_repl_run_context (session_id, run_id, tool_call_id, message_id, code) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(session_id, run_id) DO UPDATE SET tool_call_id = excluded.tool_call_id, message_id = excluded.message_id, code = excluded.code",
        params![session_id, run_id, tool_call_id, message_id, code],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn delete_run_context_in_tx(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM codemode_repl_run_context WHERE session_id = ?1 AND run_id = ?2",
        params![session_id, run_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn delete_run_context_session_in_tx(
    conn: &Connection,
    session_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM codemode_repl_run_context WHERE session_id = ?1",
        params![session_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn suspended_run_db(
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

pub(super) fn suspended_runs_for_session_db(db: &Database, session_id: &str) -> Vec<SuspendedRun> {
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
pub(super) fn save_suspended_runs_in_tx(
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

pub(super) fn delete_suspended_run_in_tx(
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

pub(super) fn delete_suspended_session_in_tx(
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

pub(super) fn delete_orphan_blobs(conn: &Connection, hashes: &[String]) -> Result<(), String> {
    for hash in hashes {
        conn.execute(
            "DELETE FROM codemode_repl_blob WHERE hash = ?1 AND NOT EXISTS (SELECT 1 FROM codemode_repl_blob_ref WHERE hash = ?1)",
            params![hash],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Deletes the session row, its blob refs, and exclusively-owned blobs.
/// Caller must already hold a transaction if atomicity with other writes matters.
pub fn delete_persisted_in_tx(conn: &Connection, session_id: &str) -> Result<(), String> {
    let released = delete_persisted_refs_in_tx(conn, session_id)?;
    delete_orphan_blobs(conn, &released)
}

/// Deletes the session row and its blob refs; returns the released blob hashes
/// (still present unless exclusively owned — caller decides when to delete them).
pub(super) fn delete_persisted_refs_in_tx(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<String>, String> {
    delete_suspended_session_in_tx(conn, session_id)?;
    delete_run_context_session_in_tx(conn, session_id)?;
    conn.execute(
        "DELETE FROM codemode_repl_session WHERE session_id = ?1",
        params![session_id],
    )
    .map_err(|e| e.to_string())?;
    let mut released: Vec<String> = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT hash FROM codemode_repl_blob_ref WHERE session_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        for row in rows {
            released.push(row.map_err(|e| e.to_string())?);
        }
    }
    conn.execute(
        "DELETE FROM codemode_repl_blob_ref WHERE session_id = ?1",
        params![session_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(released)
}

/// Deletes persisted state, deferring exclusively-owned blob deletion while
/// sibling cells are live on `entry` (upstream `pendingCleanup`): a cell still
/// in flight may fault a just-deleted blob mid-eval. Deferred hashes are
/// flushed by `flush_pending_blob_deletes` when the last run settles.
pub(super) fn delete_persisted_deferred(
    conn: &Connection,
    entry: Option<&Entry>,
    session_id: &str,
) -> Result<(), String> {
    let released = delete_persisted_refs_in_tx(conn, session_id)?;
    let busy = entry.is_some_and(|entry| !entry.active_runs.lock().is_empty());
    match entry {
        Some(entry) if busy => {
            entry.pending_blob_deletes.lock().extend(released);
            Ok(())
        }
        _ => delete_orphan_blobs(conn, &released),
    }
}

/// Deletes deferred orphan blobs recorded on `entry` (no-op when none pending
/// or when other sessions still reference the hashes).
pub(super) fn flush_pending_blob_deletes(db: &Database, entry: &Entry) {
    let hashes: Vec<String> = entry.pending_blob_deletes.lock().drain().collect();
    if hashes.is_empty() {
        return;
    }
    let _ = db.immediate(|c| delete_orphan_blobs(c, &hashes).map_err(|e| anyhow::anyhow!(e)));
}

// reason: each parameter is an independent input; a parameter struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub(super) fn save_row_in_tx(
    conn: &Connection,
    session_id: &str,
    visible_seq: i64,
    raw_root: &[u8],
    next_keys: &HashSet<String>,
    store: &TrackedStore,
    mode_key: &str,
    build: &str,
    now: i64,
) -> Result<(), String> {
    for (hash, bytes, data) in store.staged_live(next_keys) {
        conn.execute(
            "INSERT INTO codemode_repl_blob (hash, bytes, data) VALUES (?1, ?2, ?3) ON CONFLICT(hash) DO NOTHING",
            params![hash, bytes as i64, data],
        )
        .map_err(|e| e.to_string())?;
    }
    let metadata = json!({"mode": mode_key, "build": build}).to_string();
    conn.execute(
        "INSERT INTO codemode_repl_session (session_id, visible_seq, root_blob, bytes, metadata, time_updated) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(session_id) DO UPDATE SET \
           visible_seq = MAX(codemode_repl_session.visible_seq, excluded.visible_seq), \
           root_blob = excluded.root_blob, bytes = excluded.bytes, \
           metadata = excluded.metadata, time_updated = excluded.time_updated",
        params![
            session_id,
            visible_seq,
            compress(raw_root),
            raw_root.len() as i64,
            metadata,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    let prev_keys: HashSet<String> = match store.inner.lock().committed.clone() {
        Some(keys) => keys,
        None => {
            let mut stmt = conn
                .prepare("SELECT hash FROM codemode_repl_blob_ref WHERE session_id = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![session_id], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            let mut keys = HashSet::new();
            for row in rows {
                keys.insert(row.map_err(|e| e.to_string())?);
            }
            keys
        }
    };
    let removed: Vec<String> = prev_keys.difference(next_keys).cloned().collect();
    for hash in next_keys.difference(&prev_keys) {
        conn.execute(
            "INSERT INTO codemode_repl_blob_ref (session_id, hash) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![session_id, hash],
        )
        .map_err(|e| e.to_string())?;
    }
    for hash in &removed {
        conn.execute(
            "DELETE FROM codemode_repl_blob_ref WHERE session_id = ?1 AND hash = ?2",
            params![session_id, hash],
        )
        .map_err(|e| e.to_string())?;
    }
    delete_orphan_blobs(conn, &removed)
}

/// Tears down a warm handle of either backend, given the entry cancel flag.
pub(super) fn forget_handle(
    handle: Arc<WarmHandle>,
    _cancelled: Arc<std::sync::atomic::AtomicBool>,
) {
    match handle.as_ref() {
        // Dropping the final Arc disconnects and joins the actor off-thread.
        WarmHandle::Rust(_) => {}
        #[cfg(all(
            feature = "bun-prototype",
            any(target_os = "macos", target_os = "linux")
        ))]
        WarmHandle::Bun(session) => {
            let _ = session.forget(_cancelled);
        }
    }
}

/// True when `bytes` are in the snapshot format `backend` produces
/// (psychoscript for Bun, the Rust graph format otherwise). Used to refuse
/// cross-format restores on runtime transfer instead of failing in-worker.
pub(super) fn format_matches_backend(bytes: &[u8], _backend: ExecutionBackend) -> bool {
    let psychoscript = oc_codemode::repl::is_psychoscript_snapshot(bytes);
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    let expected = matches!(_backend, ExecutionBackend::BunCodeMode);
    #[cfg(not(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )))]
    let expected = false;
    psychoscript == expected
}

/// Spawns the warm handle for `runtime`'s backend (leaf-1.2.5): Bun runtimes
/// get a pinned psychoscript session bridged to `store`; every other backend
/// keeps the Rust actor thread — except in supported (bun-prototype/macOS)
/// builds, where Bun is mandatory and a non-Bun backend is an error rather
/// than a silent divergence in persisted snapshot bytes (Phase 9).
pub(super) fn spawn_warm_handle(
    runtime: CodeMode,
    session_id: &str,
    restore: Option<(Vec<u8>, Arc<dyn SessionStore>)>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
) -> Result<WarmHandle, String> {
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    if !matches!(runtime.backend(), ExecutionBackend::BunCodeMode) {
        return Err(
            "Code Mode REPL requires the Bun backend in this build; the Rust snapshot serializer is not supported here"
                .to_string(),
        );
    }
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    if matches!(runtime.backend(), ExecutionBackend::BunCodeMode) {
        let store = restore
            .as_ref()
            .map(|(_, store)| store.clone())
            .unwrap_or_else(|| {
                Arc::new(oc_codemode::repl::MemorySessionStore::new()) as Arc<dyn SessionStore>
            });
        let runtime = runtime.with_session_store(store);
        let session = Box::new(BunReplSession::new(runtime, session_id));
        if let Some((bytes, _)) = &restore {
            session.restore(bytes, cancelled.clone())?;
        }
        return Ok(WarmHandle::Bun(session));
    }
    let _ = session_id;
    Ok(WarmHandle::Rust(ReplSessionHandle::spawn_with_cancel(
        runtime, restore, cancelled,
    )?))
}

pub(super) fn fork_in_tx(
    conn: &Connection,
    source_id: &str,
    target_id: &str,
    through_seq: i64,
) -> Result<(), String> {
    let Some(row) = load_row(conn, source_id)? else {
        return Ok(());
    };
    if row.visible_seq > through_seq {
        return Ok(());
    }
    let metadata = json!({"mode": row.mode, "build": row.build}).to_string();
    conn.execute(
        "INSERT INTO codemode_repl_session (session_id, visible_seq, root_blob, bytes, metadata, time_updated) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(session_id) DO UPDATE SET visible_seq = excluded.visible_seq, \
           root_blob = excluded.root_blob, bytes = excluded.bytes, \
           metadata = excluded.metadata, time_updated = excluded.time_updated",
        params![
            target_id,
            row.visible_seq,
            row.root_blob,
            row.bytes,
            metadata,
            row.time_updated
        ],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO codemode_repl_blob_ref (session_id, hash) \
         SELECT ?1, hash FROM codemode_repl_blob_ref WHERE session_id = ?2 \
         ON CONFLICT DO NOTHING",
        params![target_id, source_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
