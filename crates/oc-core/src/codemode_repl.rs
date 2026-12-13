//! Persistent Code Mode REPL service (`core/src/codemode/repl.ts`, leaf-1.2.2):
//! warm per-session interpreters (actor threads in `oc-codemode::repl`), cold
//! binding spill to content-addressed SQLite blobs, and restore after restart.
//!
//! Divergences from upstream (driver decisions D1/D11):
//! - Rust-backend snapshots remain this port's own graph format; armed
//!   cells on the Bun backend (leaf-1.2.5) persist upstream psychoscript
//!   snapshots instead. A mode/build mismatch resets the REPL
//!   (empty-notice path), and the two formats never cross-restore.
//! - Mid-cell suspend/resume runs through the Bun pinned-worker demux
//!   (leaf-1.2.4); interrupting a Rust cell is ordinary one-shot interruption.
//! - Runtime transfer (host/tool inventory changed between cells) snapshots and
//!   restores onto the new runtime on every identity change.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as Json, json};
use tokio_util::sync::CancellationToken;

use oc_codemode::codemode::{CodeMode, ExecResult, ExecutionBackend};
#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
use oc_codemode::repl::BunReplSession;
use oc_codemode::repl::{
    BindingInfo, CellOutcome, ReplSessionHandle, SessionStore, is_untouched_global_this,
};
use oc_schema::message::{AssistantContent, CompactionStatus, Message, ToolState};
use oc_storage::Database;

/// Cells a binding may sit untouched before it spills (upstream `UNLOAD_AFTER_CELLS`).
pub const UNLOAD_AFTER_CELLS: u64 = 5;
/// Bindings at or above this shallow size hint spill immediately after each cell.
pub const UNLOAD_IMMEDIATE_SIZE_HINT: usize = 512 * 1024;
/// Idle warm-entry TTLs (upstream `IDLE_TTL_MS` / `SUBAGENT_IDLE_TTL_MS`).
pub const IDLE_TTL_MS: i64 = 30 * 60_000;
pub const SUBAGENT_IDLE_TTL_MS: i64 = 5 * 60_000;

pub const NOTICE_KIND: &str = "repl-reset";
pub const EMPTY_NOTICE: &str = "The Code Mode REPL is empty: variables, functions, and classes from earlier execute calls do not exist here (even if a compaction summary lists them). Redefine what you need before using it, and check before repeating side-effecting actions.";

/// Snapshot build identity stored in `metadata.build`: app version plus the
/// serializer format version, so a format bump invalidates old rows exactly
/// like an upstream build bump.
pub fn build_id() -> String {
    format!("{}+repl1", env!("CARGO_PKG_VERSION"))
}

/// Build identity for Bun/psychoscript snapshots (leaf-1.2.5): distinct from
/// the Rust graph format so the two never cross-restore.
pub fn build_id_for(backend: ExecutionBackend) -> String {
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    if matches!(backend, ExecutionBackend::BunCodeMode) {
        return format!("{}+bun1", env!("CARGO_PKG_VERSION"));
    }
    let _ = backend;
    build_id()
}

/// The Bun build id regardless of whether the variant is compiled in this
/// configuration (used by the emptiness check, which must recognize Bun
/// rows even in default-feature builds).
fn bun_build_id() -> String {
    format!("{}+bun1", env!("CARGO_PKG_VERSION"))
}

/// Warm handle over either backend session (leaf-1.2.5): the Rust actor
/// thread or the Bun pinned-worker psychoscript session. Both expose the
/// same cell/commit surface the service drives.
enum WarmHandle {
    Rust(ReplSessionHandle),
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    Bun(Box<BunReplSession>),
}

impl WarmHandle {
    fn eval_cell(
        &self,
        _run_id: &str,
        code: &str,
        bindings: &[(String, Json)],
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<CellOutcome, String> {
        match self {
            WarmHandle::Rust(handle) => handle.eval_cell(code, bindings),
            #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
            WarmHandle::Bun(session) => {
                let result =
                    session.eval_cell_with_bindings(_run_id, code, _cancelled.clone(), bindings)?;
                let bindings_now = session.bindings(_cancelled)?;
                let cell_counter = bindings_now.iter().map(|b| b.last_cell).max().unwrap_or(0);
                Ok(CellOutcome {
                    result,
                    bindings: bindings_now,
                    cell_counter,
                })
            }
        }
    }

    fn unload(
        &self,
        names: &[String],
        _store: Arc<dyn SessionStore>,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<(String, String)>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.unload(names, _store),
            #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
            WarmHandle::Bun(session) => session.unload(names, _cancelled),
        }
    }

    fn bindings(
        &self,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<BindingInfo>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.bindings(),
            #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
            WarmHandle::Bun(session) => session.bindings(_cancelled),
        }
    }

    fn snapshot(&self, _cancelled: Arc<std::sync::atomic::AtomicBool>) -> Result<Vec<u8>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.snapshot(),
            #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
            WarmHandle::Bun(session) => session.save(_cancelled),
        }
    }
}

/// Stable identifier for the Code Mode REPL extension profile (upstream `modeKey`).
pub fn mode_key(agents: bool) -> String {
    if agents {
        "full:agents".into()
    } else {
        "full:plain".into()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn compress(bytes: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(bytes, 1).unwrap_or_else(|_| bytes.to_vec())
}

fn decompress(bytes: &[u8]) -> Result<Vec<u8>, String> {
    zstd::bulk::decompress(bytes, 1 << 26).map_err(|e| format!("unreadable REPL blob: {e}"))
}

// ---------------------------------------------------------------------------
// Tracked store (staged writes flushed inside the save transaction)
// ---------------------------------------------------------------------------

struct TrackedInner {
    pending: HashMap<String, (usize, Vec<u8>)>,
    committed: Option<HashSet<String>>,
}

/// [`SessionStore`] staging writes in memory; the core flushes them inside the
/// snapshot-save transaction so cancelled cells never strand orphan blobs
/// (upstream `makeStore`).
pub struct TrackedStore {
    db: Database,
    inner: Mutex<TrackedInner>,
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

    fn staged_live(&self, live: &HashSet<String>) -> Vec<(String, usize, Vec<u8>)> {
        self.inner
            .lock()
            .unwrap()
            .pending
            .iter()
            .filter(|(hash, _)| live.contains(*hash))
            .map(|(h, (n, d))| (h.clone(), *n, d.clone()))
            .collect()
    }

    fn finish_commit(&self, keys: HashSet<String>) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending.clear();
        inner.committed = Some(keys);
    }

    fn discard_pending(&self) {
        self.inner.lock().unwrap().pending.clear();
    }
}

impl SessionStore for TrackedStore {
    fn put(&self, bytes: &[u8]) -> String {
        let hash = oc_codemode::repl::repl_hash(bytes);
        let mut inner = self.inner.lock().unwrap();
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
            let inner = self.inner.lock().unwrap();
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

fn load_row(conn: &Connection, session_id: &str) -> Result<Option<SessionRow>, String> {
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

fn load_row_db(db: &Database, session_id: &str) -> Option<SessionRow> {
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

fn delete_orphan_blobs(conn: &Connection, hashes: &[String]) -> Result<(), String> {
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
    delete_orphan_blobs(conn, &released)
}

#[allow(clippy::too_many_arguments)]
fn save_row_in_tx(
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
    let prev_keys: HashSet<String> = match store.inner.lock().unwrap().committed.clone() {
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
fn forget_handle(handle: WarmHandle, _cancelled: Arc<std::sync::atomic::AtomicBool>) {
    match handle {
        WarmHandle::Rust(handle) => handle.forget(),
        #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
        WarmHandle::Bun(session) => {
            let _ = session.forget(_cancelled);
        }
    }
}

/// True when `bytes` are in the snapshot format `backend` produces
/// (psychoscript for Bun, the Rust graph format otherwise). Used to refuse
/// cross-format restores on runtime transfer instead of failing in-worker.
fn format_matches_backend(bytes: &[u8], _backend: ExecutionBackend) -> bool {
    let psychoscript = oc_codemode::repl::is_psychoscript_snapshot(bytes);
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    let expected = matches!(_backend, ExecutionBackend::BunCodeMode);
    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    let expected = false;
    psychoscript == expected
}

/// Spawns the warm handle for `runtime`'s backend (leaf-1.2.5): Bun runtimes
/// get a pinned psychoscript session bridged to `store`; every other backend
/// keeps the Rust actor thread — except in supported (bun-prototype/macOS)
/// builds, where Bun is mandatory and a non-Bun backend is an error rather
/// than a silent divergence in persisted snapshot bytes (Phase 9).
fn spawn_warm_handle(
    runtime: CodeMode,
    session_id: &str,
    restore: Option<(Vec<u8>, Arc<dyn SessionStore>)>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
) -> Result<WarmHandle, String> {
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    if !matches!(runtime.backend(), ExecutionBackend::BunCodeMode) {
        return Err(
            "Code Mode REPL requires the Bun backend in this build; the Rust snapshot serializer is not supported here"
                .to_string(),
        );
    }
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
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

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

struct EntryState {
    handle: Option<WarmHandle>,
    backend: ExecutionBackend,
    store: Option<Arc<TrackedStore>>,
    runtime_id: usize,
    mode_key: String,
    persisted: bool,
    max_visible_seq: i64,
    last_used_ms: i64,
    location: Option<String>,
    subagent: bool,
    active_runs: HashSet<String>,
    busy: bool,
}

struct Entry {
    state: Mutex<EntryState>,
    /// Caller-owned cancellation flag for the warm actor (execute_in sets it).
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Entry {
    fn new() -> Entry {
        Entry {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            state: Mutex::new(EntryState {
                handle: None,
                backend: ExecutionBackend::Rust,
                store: None,
                runtime_id: 0,
                mode_key: String::new(),
                persisted: false,
                max_visible_seq: 0,
                last_used_ms: 0,
                location: None,
                subagent: false,
                active_runs: HashSet::new(),
                busy: false,
            }),
        }
    }
}

/// Warm REPL session service (upstream `CodeModeRepl.Interface` minus the
/// deferred suspend/resume surface of leaf-1.2.3).
pub struct ReplService {
    db: Database,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    background: Mutex<HashMap<String, HashSet<String>>>,
    pending_background: Mutex<HashSet<String>>,
}

impl ReplService {
    pub fn new(db: Database) -> Arc<ReplService> {
        Arc::new(ReplService {
            db,
            entries: Mutex::new(HashMap::new()),
            background: Mutex::new(HashMap::new()),
            pending_background: Mutex::new(HashSet::new()),
        })
    }

    fn entry(&self, session_id: &str) -> Arc<Entry> {
        self.entries
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Entry::new()))
            .clone()
    }

    /// Pure read-only emptiness check (upstream `isEmpty`): never deletes;
    /// a mode/build mismatch reads as empty and is cleared lazily on next cell.
    pub fn is_empty(&self, session_id: &str, expected_mode_key: &str) -> bool {
        if let Some(entry) = self.entries.lock().unwrap().get(session_id).cloned() {
            let st = entry.state.lock().unwrap();
            if st.busy || !st.active_runs.is_empty() {
                return false;
            }
            if st.handle.is_some() && st.mode_key == expected_mode_key {
                return false;
            }
        }
        let row = load_row_db(&self.db, session_id);
        match row {
            None => true,
            Some(row) => {
                row.mode.as_deref() != Some(expected_mode_key)
                    || !matches!(
                        row.build.as_deref(),
                        Some(b) if b == build_id() || b == bun_build_id()
                    )
            }
        }
    }

    /// Drops the warm in-memory interpreter without touching persisted state.
    pub fn forget(&self, session_id: &str) {
        if let Some(entry) = self.entries.lock().unwrap().remove(session_id)
            && let Some(handle) = entry.state.lock().unwrap().handle.take()
        {
            forget_handle(handle, entry.cancel.clone());
        }
        self.background.lock().unwrap().remove(session_id);
    }

    /// Evicts idle warm entries tagged with `location` (directory + workspace key).
    pub fn forget_location(&self, location_key: &str) -> usize {
        let mut evicted = 0;
        let mut map = self.entries.lock().unwrap();
        map.retain(|_, entry| {
            let mut st = entry.state.lock().unwrap();
            let hit = st.location.as_deref() == Some(location_key)
                && !st.busy
                && st.active_runs.is_empty();
            if hit {
                if let Some(handle) = st.handle.take() {
                    forget_handle(handle, entry.cancel.clone());
                }
                evicted += 1;
            }
            !hit
        });
        evicted
    }

    pub fn is_warm(&self, session_id: &str) -> bool {
        match self.entries.lock().unwrap().get(session_id) {
            Some(entry) => entry.state.lock().unwrap().handle.is_some(),
            None => false,
        }
    }

    /// Evicts idle warm entries past their TTL (subagent entries age faster).
    pub fn sweep_idle(&self, now_ms: i64) -> usize {
        let mut evicted = 0;
        let mut map = self.entries.lock().unwrap();
        map.retain(|_, entry| {
            let mut st = entry.state.lock().unwrap();
            let ttl = if st.subagent {
                SUBAGENT_IDLE_TTL_MS
            } else {
                IDLE_TTL_MS
            };
            let hit = !st.busy
                && st.active_runs.is_empty()
                && now_ms - st.last_used_ms >= ttl
                && st.last_used_ms > 0;
            if hit {
                if let Some(handle) = st.handle.take() {
                    forget_handle(handle, entry.cancel.clone());
                }
                evicted += 1;
            }
            !hit
        });
        evicted
    }

    pub fn mark_background(&self, session_id: &str, run_id: &str) {
        let live = self
            .entries
            .lock()
            .unwrap()
            .get(session_id)
            .map(|entry| {
                let st = entry.state.lock().unwrap();
                st.busy || st.active_runs.contains(run_id)
            })
            .unwrap_or(false);
        if live {
            self.background
                .lock()
                .unwrap()
                .entry(session_id.to_string())
                .or_default()
                .insert(run_id.to_string());
            self.pending_background.lock().unwrap().remove(run_id);
        } else {
            self.pending_background
                .lock()
                .unwrap()
                .insert(run_id.to_string());
        }
    }

    pub fn unmark_background(&self, run_id: &str) {
        self.pending_background.lock().unwrap().remove(run_id);
    }

    pub fn background_runs(&self, session_id: &str) -> Vec<String> {
        let mut out = HashSet::new();
        if let Some(set) = self.background.lock().unwrap().get(session_id) {
            out.extend(set.iter().cloned());
        }
        let pending = self.pending_background.lock().unwrap();
        if let Some(entry) = self.entries.lock().unwrap().get(session_id) {
            let st = entry.state.lock().unwrap();
            for run in &st.active_runs {
                if pending.contains(run) {
                    out.insert(run.clone());
                }
            }
        }
        out.into_iter().collect()
    }

    pub fn active_runs(&self, session_id: &str, run_id: Option<&str>) -> Vec<String> {
        let Some(entry) = self.entries.lock().unwrap().get(session_id).cloned() else {
            return Vec::new();
        };
        let st = entry.state.lock().unwrap();
        if let Some(run) = run_id
            && !st.active_runs.contains(run)
        {
            return Vec::new();
        }
        st.active_runs.iter().cloned().collect()
    }

    /// Removes persisted state and blob refs owned exclusively by the session.
    pub fn release_session(&self, session_id: &str) {
        self.forget(session_id);
        let session_id = session_id.to_string();
        let _ = self
            .db
            .immediate(|c| delete_persisted_in_tx(c, &session_id).map_err(|e| anyhow::anyhow!(e)));
    }

    pub fn release_session_in_tx(&self, conn: &Connection, session_id: &str) -> Result<(), String> {
        delete_persisted_in_tx(conn, session_id)
    }

    /// Drops persisted state when its latest cell is at or after `seq`.
    pub fn release_from(&self, session_id: &str, seq: i64) {
        self.forget(session_id);
        let session_id = session_id.to_string();
        let _ = self.db.immediate(|c| {
            let row = load_row(c, &session_id).map_err(|e| anyhow::anyhow!(e))?;
            if let Some(row) = row
                && row.visible_seq >= seq
            {
                delete_persisted_in_tx(c, &session_id).map_err(|e| anyhow::anyhow!(e))?;
            }
            Ok(())
        });
    }

    pub fn release_from_in_tx(
        &self,
        conn: &Connection,
        session_id: &str,
        seq: i64,
    ) -> Result<(), String> {
        if let Some(row) = load_row(conn, session_id)?
            && row.visible_seq >= seq
        {
            delete_persisted_in_tx(conn, session_id)?;
        }
        Ok(())
    }

    /// Shares the parent's persisted snapshot and blob refs with the target when
    /// the fork point is at or after the parent's latest persisted cell.
    pub fn fork(&self, source_id: &str, target_id: &str, through_seq: Option<i64>) {
        let Some(through) = through_seq else { return };
        self.forget(target_id);
        let (source_id, target_id) = (source_id.to_string(), target_id.to_string());
        let _ = self.db.immediate(|c| {
            fork_in_tx(c, &source_id, &target_id, through).map_err(|e| anyhow::anyhow!(e))
        });
    }

    pub fn fork_in_tx(
        &self,
        conn: &Connection,
        source_id: &str,
        target_id: &str,
        through_seq: i64,
    ) -> Result<(), String> {
        fork_in_tx(conn, source_id, target_id, through_seq)
    }

    /// Spawns (or restores) the warm handle for `st` using `runtime`.
    #[allow(clippy::too_many_arguments)]
    fn spawn_locked(
        &self,
        entry: &Entry,
        st: &mut EntryState,
        session_id: &str,
        runtime: CodeMode,
        runtime_id: usize,
        mode_key: &str,
        restore: Option<(Vec<u8>, Arc<TrackedStore>)>,
    ) -> Result<(), String> {
        let (bytes, store) = match restore {
            Some((bytes, store)) => (Some(bytes), store),
            None => {
                let connected = load_row_db(&self.db, session_id);
                match connected {
                    Some(row)
                        if row.mode.as_deref() == Some(mode_key)
                            && row.build.as_deref()
                                == Some(build_id_for(runtime.backend()).as_str()) =>
                    {
                        match decompress(&row.root_blob) {
                            Ok(raw) => (
                                Some(raw),
                                Arc::new(TrackedStore::new(self.db.clone(), None)),
                            ),
                            Err(_) => (
                                None,
                                Arc::new(TrackedStore::new(self.db.clone(), Some(HashSet::new()))),
                            ),
                        }
                    }
                    Some(_) => {
                        // Mode/build mismatch: clear the stale snapshot before this cell.
                        let sid = session_id.to_string();
                        let _ = self.db.immediate(|c| {
                            delete_persisted_in_tx(c, &sid).map_err(|e| anyhow::anyhow!(e))
                        });
                        (
                            None,
                            Arc::new(TrackedStore::new(self.db.clone(), Some(HashSet::new()))),
                        )
                    }
                    None => (
                        None,
                        Arc::new(TrackedStore::new(self.db.clone(), Some(HashSet::new()))),
                    ),
                }
            }
        };
        let was_restore = bytes.is_some();
        let spawn_restore = bytes.map(|b| (b, store.clone() as Arc<dyn SessionStore>));
        let backend = runtime.backend();
        let handle = spawn_warm_handle(runtime, session_id, spawn_restore, entry.cancel.clone())?;
        if let Some(row) = load_row_db(&self.db, session_id) {
            st.max_visible_seq = st.max_visible_seq.max(row.visible_seq);
        }
        if was_restore {
            st.persisted = true;
        }
        st.store = Some(store);
        st.backend = backend;
        st.handle = Some(handle);
        st.runtime_id = runtime_id;
        st.mode_key = mode_key.to_string();
        Ok(())
    }

    /// Runs one REPL cell end to end: ensure warm session (restore/transfer),
    /// evaluate, spill cold bindings, persist the root snapshot.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_cell(
        self: &Arc<ReplService>,
        session_id: &str,
        message_id: Option<&str>,
        run_id: &str,
        mode_key: &str,
        subagent: bool,
        location_key: Option<String>,
        runtime: Arc<CodeMode>,
        code: &str,
        bindings: &[(String, Json)],
        cancel: Option<CancellationToken>,
    ) -> ExecResult {
        let service = self.clone();
        let entry = self.entry(session_id);
        let session_id = session_id.to_string();
        let message_id = message_id.map(String::from);
        let run_id = run_id.to_string();
        let mode_key = mode_key.to_string();
        let code = code.to_string();
        let bindings = bindings.to_vec();
        let runtime_id = Arc::as_ptr(&runtime) as usize;
        let joined = tokio::task::spawn_blocking(move || {
            service.run_cell_blocking(
                &entry,
                &session_id,
                message_id.as_deref(),
                &run_id,
                &mode_key,
                subagent,
                location_key,
                runtime,
                runtime_id,
                &code,
                &bindings,
                cancel,
            )
        })
        .await;
        match joined {
            Ok(result) => result,
            Err(e) => ExecResult::Failure {
                error: oc_codemode::interp::errors::Diagnostic::new(
                    oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                    format!("REPL cell task failed: {e}"),
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_cell_blocking(
        &self,
        entry: &Entry,
        session_id: &str,
        message_id: Option<&str>,
        run_id: &str,
        mode_key: &str,
        subagent: bool,
        location_key: Option<String>,
        runtime: Arc<CodeMode>,
        runtime_id: usize,
        code: &str,
        bindings: &[(String, Json)],
        cancel: Option<CancellationToken>,
    ) -> ExecResult {
        let mut st = entry.state.lock().unwrap();
        st.busy = true;
        st.active_runs.insert(run_id.to_string());
        if location_key.is_some() {
            st.location = location_key;
        }
        st.subagent = subagent;
        let acquired =
            self.acquire_handle(entry, &mut st, session_id, runtime, runtime_id, mode_key);
        let result = match acquired {
            Ok(()) => self.eval_and_commit(
                entry, &mut st, session_id, message_id, run_id, code, bindings, cancel,
            ),
            Err(e) => ExecResult::Failure {
                error: oc_codemode::interp::errors::Diagnostic::new(
                    oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                    e,
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            },
        };
        st.busy = false;
        st.active_runs.remove(run_id);
        st.last_used_ms = now_ms();
        result
    }

    fn acquire_handle(
        &self,
        entry: &Entry,
        st: &mut EntryState,
        session_id: &str,
        runtime: Arc<CodeMode>,
        runtime_id: usize,
        mode_key: &str,
    ) -> Result<(), String> {
        if st.handle.is_some() {
            if st.runtime_id == runtime_id && st.mode_key == mode_key {
                return Ok(());
            }
            // Runtime or mode changed: transfer state onto the new runtime when
            // the mode still matches; a mode change starts fresh.
            let old = st.handle.take();
            let store = st.store.take();
            if st.mode_key == mode_key {
                if let (Some(handle), Some(store)) = (old, store) {
                    match handle.snapshot(entry.cancel.clone()) {
                        Ok(bytes) => {
                            forget_handle(handle, entry.cancel.clone());
                            // Never feed one backend's snapshot format to
                            // another: a format mismatch spawns fresh
                            // (bindings start empty) instead of failing the
                            // cross-format restore inside the worker.
                            let restore = format_matches_backend(&bytes, (*runtime).backend())
                                .then_some((bytes, store.clone() as Arc<dyn SessionStore>));
                            let spawn = spawn_warm_handle(
                                (*runtime).clone(),
                                session_id,
                                restore,
                                entry.cancel.clone(),
                            );
                            return match spawn {
                                Ok(handle) => {
                                    st.backend = (*runtime).backend();
                                    st.handle = Some(handle);
                                    st.store = Some(store);
                                    st.runtime_id = runtime_id;
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            };
                        }
                        Err(e) => {
                            forget_handle(handle, entry.cancel.clone());
                            return Err(format!("REPL runtime transfer failed: {e}"));
                        }
                    }
                }
            } else if let Some(handle) = old {
                forget_handle(handle, entry.cancel.clone());
            }
            st.store = None;
            st.persisted = false;
        }
        self.spawn_locked(
            entry,
            st,
            session_id,
            (*runtime).clone(),
            runtime_id,
            mode_key,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_and_commit(
        &self,
        entry: &Entry,
        st: &mut EntryState,
        session_id: &str,
        message_id: Option<&str>,
        run_id: &str,
        code: &str,
        bindings: &[(String, Json)],
        cancel: Option<CancellationToken>,
    ) -> ExecResult {
        let outcome = {
            let handle = st.handle.as_ref().expect("handle acquired");
            handle.eval_cell(run_id, code, bindings, entry.cancel.clone())
        };
        let outcome: CellOutcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                // Session died mid-cell: evict, commit nothing (persisted row stands).
                if let Some(handle) = st.handle.take() {
                    forget_handle(handle, entry.cancel.clone());
                }
                st.store = None;
                return ExecResult::Failure {
                    error: oc_codemode::interp::errors::Diagnostic::new(
                        oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                        e,
                    ),
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                };
            }
        };
        let _ = cancel;
        let result = outcome.result;
        // Commit (upstream commitEntry): skip the empty first cell, spill cold
        // bindings, then snapshot + save in one transaction.
        let has_user_bindings = outcome
            .bindings
            .iter()
            .any(|b| !is_untouched_global_this(b));
        if !st.persisted && !has_user_bindings {
            return result;
        }
        let counter = outcome
            .bindings
            .iter()
            .map(|b| b.last_cell)
            .chain(std::iter::once(outcome.cell_counter))
            .max()
            .unwrap_or(0);
        let cold: Vec<String> = outcome
            .bindings
            .iter()
            .filter(|b| {
                b.loaded
                    && !is_untouched_global_this(b)
                    && (b.size_hint >= UNLOAD_IMMEDIATE_SIZE_HINT
                        || (counter > UNLOAD_AFTER_CELLS
                            && b.last_cell + UNLOAD_AFTER_CELLS <= counter))
            })
            .map(|b| b.name.clone())
            .collect();
        let Some(store) = st.store.clone() else {
            return result;
        };
        if !cold.is_empty()
            && let Some(handle) = st.handle.as_ref()
            && let Err(e) = handle.unload(
                &cold,
                store.clone() as Arc<dyn SessionStore>,
                entry.cancel.clone(),
            )
        {
            tracing::warn!(sessionID = session_id, "REPL unload failed: {e}");
            return result;
        }
        let raw = match st
            .handle
            .as_ref()
            .and_then(|h| h.snapshot(entry.cancel.clone()).ok())
        {
            Some(raw) => raw,
            None => {
                tracing::warn!(
                    sessionID = session_id,
                    "failed to capture Code Mode REPL snapshot"
                );
                return result;
            }
        };
        let bindings = st
            .handle
            .as_ref()
            .and_then(|h| h.bindings(entry.cancel.clone()).ok())
            .unwrap_or_else(|| outcome.bindings.clone());
        let next_keys: HashSet<String> = bindings
            .iter()
            .filter_map(|b| b.store_key.clone())
            .collect();
        let mut visible_seq = st.max_visible_seq;
        if let Some(mid) = message_id
            && let Ok(Some(seq)) = self.db.with(|c| {
                c.query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, mid],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
            })
        {
            visible_seq = visible_seq.max(seq);
        }
        let db = self.db.clone();
        let sid = session_id.to_string();
        let mk = st.mode_key.clone();
        let build = build_id_for(st.backend);
        let now = now_ms();
        let saved = db.immediate(|c| {
            save_row_in_tx(
                c,
                &sid,
                visible_seq,
                &raw,
                &next_keys,
                &store,
                &mk,
                &build,
                now,
            )
            .map_err(|e| anyhow::anyhow!(e))
        });
        match saved {
            Ok(()) => {
                store.finish_commit(next_keys);
                st.persisted = true;
                st.max_visible_seq = visible_seq;
            }
            Err(e) => {
                tracing::warn!(
                    sessionID = session_id,
                    "failed to persist Code Mode REPL snapshot: {e}"
                );
                store.discard_pending();
            }
        }
        result
    }

    /// The live session cancellation flag for `session_id`, for execute_in's
    /// cancel select to set while a cell runs in the blocking task.
    pub fn cancel_token_of(&self, session_id: &str) -> Arc<std::sync::atomic::AtomicBool> {
        self.entry(session_id).cancel.clone()
    }
}

fn fork_in_tx(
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

// ---------------------------------------------------------------------------
// Suspend bookkeeping (leaf-1.2.3): pure state mirroring upstream repl.ts
// suspendEntryOnce/flushSuspendedOnce/resume/dropResumed registries. The
// snapshot payloads themselves are produced by the Bun psychoscript worker
// (see oc-codemode::repl::BunReplSession); this layer owns dedupe hashes,
// pre-discarded runs, and the staged-blob flush transaction shape.
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct SuspendGate {
    consumed_hashes: std::collections::HashSet<String>,
    pending_dropped: HashMap<String, std::collections::HashSet<String>>,
}

impl SuspendGate {
    /// Records a snapshot hash as consumed; returns false if it already was
    /// (upstream `consumedHashes` dedupe: a second resume must fail).
    pub fn consume(&mut self, hash: &str) -> bool {
        self.consumed_hashes.insert(hash.to_string())
    }

    pub fn is_consumed(&self, hash: &str) -> bool {
        self.consumed_hashes.contains(hash)
    }

    /// Pre-discards a run from a not-yet-consumed suspended snapshot
    /// (upstream `pendingDroppedRuns`, e.g. drop before resume after restart).
    pub fn pre_drop(&mut self, hash: &str, run_id: &str) {
        if self.consumed_hashes.contains(hash) {
            return;
        }
        self.pending_dropped
            .entry(hash.to_string())
            .or_default()
            .insert(run_id.to_string());
    }

    /// Drains pre-dropped runs for a hash being resumed now.
    pub fn take_dropped(&mut self, hash: &str) -> std::collections::HashSet<String> {
        self.pending_dropped.remove(hash).unwrap_or_default()
    }
}

/// SQL for the suspend-time staged-blob flush (upstream `flushPendingBlobs`):
/// inserts live staged blobs + refs in one transaction WITHOUT touching the
/// root snapshot row. Returns the hashes flushed.
pub fn flush_suspended_blobs_in_tx(
    conn: &rusqlite::Connection,
    session_id: &str,
    staged: &[(String, usize, Vec<u8>)],
) -> Result<Vec<String>, String> {
    let mut flushed = Vec::new();
    for (hash, bytes, data) in staged {
        conn.execute(
            "INSERT INTO codemode_repl_blob (hash, bytes, data) VALUES (?1, ?2, ?3) ON CONFLICT(hash) DO NOTHING",
            rusqlite::params![hash, *bytes as i64, data],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO codemode_repl_blob_ref (session_id, hash) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            rusqlite::params![session_id, hash],
        )
        .map_err(|e| e.to_string())?;
        flushed.push(hash.clone());
    }
    Ok(flushed)
}

/// True if history has a completed `execute` call or compaction since the last
/// empty-REPL notice (upstream `needsEmptyNotice`).
pub fn needs_empty_notice(messages: &[Message]) -> bool {
    for message in messages.iter().rev() {
        match message {
            Message::Synthetic { metadata, .. } => {
                if let Some(meta) = metadata
                    && meta.get("notice").and_then(|v| v.as_str()) == Some(NOTICE_KIND)
                {
                    return false;
                }
            }
            Message::Compaction(c) => {
                if matches!(c.status, CompactionStatus::Completed { .. }) {
                    return true;
                }
            }
            Message::Assistant(a)
                if a.content.iter().any(|part| {
                    matches!(part, AssistantContent::Tool { name, state, .. }
                        if name == "execute" && matches!(&**state, ToolState::Completed { .. }))
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use oc_codemode::codemode::ExecutionLimits;
    use oc_codemode::host::{Host, ToolCallError};
    use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    use std::sync::atomic::AtomicBool;

    struct PingHost;
    impl Host for PingHost {
        fn call(
            &self,
            path: &str,
            input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let path = path.to_string();
            Box::pin(async move {
                match path.as_str() {
                    "ping" => {
                        let n = input
                            .as_ref()
                            .and_then(|v| v.get("n"))
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        Ok(Some(json!({"out": n + 1.0})))
                    }
                    "pong" => Ok(Some(json!({"ok": true}))),
                    _ => Err(ToolCallError::failure("unknown tool")),
                }
            })
        }
    }

    fn runtime(with_pong: bool) -> Arc<CodeMode> {
        let mut tools = vec![ToolEntry::Tool(Box::new(
            ToolDef::new(
                "ping",
                "ping",
                json!({"type": "object", "properties": {"n": {"type": "number"}}, "required": ["n"]}),
            )
            .with_output(json!({"type": "object", "properties": {"out": {"type": "number"}}})),
        ))];
        if with_pong {
            tools.push(ToolEntry::Tool(Box::new(
                ToolDef::new("pong", "pong", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}),
                    ),
            )));
        }
        Arc::new(
            CodeMode::new(
                tools,
                Arc::new(PingHost),
                vec![],
                ExecutionLimits::default(),
            )
            .unwrap(),
        )
    }

    /// Leaf-1.2.5 (G8): an armed cell on the Bun backend must persist a
    /// psychoscript snapshot through the core ReplService and restore it in a
    /// fresh service on the same DB (cross-restart byte compatibility).
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_bun_psychoscript_snapshot_survives_restart() {
        use oc_codemode::codemode::ExecutionBackend;
        if !std::path::Path::new("/opt/homebrew/bin/bun").exists() {
            eprintln!("skipping Bun psychoscript test: no bun binary");
            return;
        }
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = Arc::new(
            (*runtime(false))
                .clone()
                .with_execution_backend(ExecutionBackend::BunCodeMode),
        );
        let r1 = cell(
            &svc,
            "ses_repl_1",
            "b1",
            &rt,
            "const marker = 'psy'.repeat(6000); const fn = async () => marker.length; marker.length",
        );
        assert_eq!(value(&r1), json!(18000));
        // Persisted root snapshot must be a psychoscript snapshot (header
        // module tag), not the Rust graph format.
        let (root_blob, metadata): (Vec<u8>, String) = t
            .db
            .with(|c| {
                c.query_row(
                    "SELECT root_blob, metadata FROM codemode_repl_session WHERE session_id = 'ses_repl_1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .unwrap()
            .expect("persisted REPL row");
        let raw = decompress(&root_blob).expect("root blob decompresses");
        assert!(
            oc_codemode::repl::is_psychoscript_snapshot(&raw),
            "persisted snapshot is not psychoscript: first bytes {:?}",
            &raw[..raw.len().min(16)]
        );
        assert!(
            metadata.contains("\"build\":\"") && metadata.contains("bun"),
            "metadata build must name the Bun backend: {metadata}"
        );
        drop(svc);
        let svc2 = ReplService::new(t.db.clone());
        let rt2 = Arc::new(
            (*runtime(true))
                .clone()
                .with_execution_backend(ExecutionBackend::BunCodeMode),
        );
        let r2 = cell(
            &svc2,
            "ses_repl_1",
            "b2",
            &rt2,
            "[await fn(), (await tools.pong({})).ok, typeof marker]",
        );
        assert_eq!(value(&r2), json!([18000, true, "string"]));
    }

    // `dir` is RAII keep-alive for the temp DB directory; only the
    // Rust-backend tests read it back.
    #[allow(dead_code)]
    struct TestDb {
        dir: tempfile::TempDir,
        db: Database,
    }

    fn test_db() -> TestDb {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("repl.db");
        let db = Database::open(&path, dir.path()).expect("open db");
        seed_project_session(&db, "ses_repl_1");
        TestDb { dir, db }
    }

    fn seed_project_session(db: &Database, session: &str) {
        db.with(|c| {
            c.execute_batch(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/project', 0, 0, '[]');",
            )?;
            c.execute(
                "INSERT OR IGNORE INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES (?1, 'global', ?1, '/project', 'test', 0, 0)",
                params![session],
            )?;
            Ok(())
        })
        .expect("seed session");
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    fn seed_session(db: &Database, session: &str) {
        seed_project_session(db, session);
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    fn insert_message(db: &Database, session: &str, id: &str, seq: i64) {
        db.with(|c| {
            c.execute(
                "INSERT INTO session_message (id, session_id, seq, type, data, time_created, time_updated) VALUES (?1, ?2, ?3, 'assistant', '{}', 0, 0)",
                params![id, session, seq],
            )?;
            Ok(())
        })
        .expect("insert message");
    }

    fn cell(
        svc: &Arc<ReplService>,
        session: &str,
        run: &str,
        rt: &Arc<CodeMode>,
        code: &str,
    ) -> ExecResult {
        cell_msg(svc, session, None, run, rt, code, &[])
    }

    fn cell_msg(
        svc: &Arc<ReplService>,
        session: &str,
        message: Option<&str>,
        run: &str,
        rt: &Arc<CodeMode>,
        code: &str,
        bindings: &[(String, Json)],
    ) -> ExecResult {
        let fut = svc.run_cell(
            session,
            message,
            run,
            "full:plain",
            false,
            Some("/project\0".into()),
            rt.clone(),
            code,
            bindings,
            None,
        );
        futures::executor::block_on(fut)
    }

    fn value(result: &ExecResult) -> Json {
        match result {
            ExecResult::Success { value, .. } => value.clone(),
            other => panic!("expected success, got {other:?}"),
        }
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    fn blob_count(db: &Database) -> i64 {
        db.with(|c| {
            c.query_row("SELECT COUNT(*) FROM codemode_repl_blob", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .unwrap()
    }

    #[test]
    fn codemode_repl_suspend_gate_consumed_and_predropped() {
        let mut gate = SuspendGate::default();
        assert!(gate.consume("hash-a"));
        assert!(
            !gate.consume("hash-a"),
            "second resume of same snapshot must fail"
        );
        assert!(gate.is_consumed("hash-a"));
        gate.pre_drop("hash-b", "run_b");
        gate.pre_drop("hash-b", "run_c");
        // Already-consumed hash ignores late pre-drops.
        gate.pre_drop("hash-a", "run_x");
        assert_eq!(gate.take_dropped("hash-a").len(), 0);
        let dropped = gate.take_dropped("hash-b");
        assert!(dropped.contains("run_b") && dropped.contains("run_c"));
        assert_eq!(gate.take_dropped("hash-b").len(), 0, "drained once");
    }

    #[test]
    fn codemode_repl_flush_suspended_blobs_without_root_row() {
        let t = test_db();
        let staged = vec![
            ("h1".to_string(), 3usize, vec![1u8, 2, 3]),
            ("h2".to_string(), 2usize, vec![4u8, 5]),
        ];
        let flushed =
            t.db.immediate(|c| {
                flush_suspended_blobs_in_tx(c, "ses_repl_1", &staged)
                    .map_err(|e| anyhow::anyhow!(e))
            })
            .expect("flush");
        assert_eq!(flushed, vec!["h1".to_string(), "h2".to_string()]);
        let (blobs, refs, roots): (i64, i64, i64) = t
            .db
            .with(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM codemode_repl_blob", [], |r| r.get(0))?,
                    c.query_row(
                        "SELECT COUNT(*) FROM codemode_repl_blob_ref WHERE session_id = 'ses_repl_1'",
                        [],
                        |r| r.get(0),
                    )?,
                    c.query_row("SELECT COUNT(*) FROM codemode_repl_session", [], |r| {
                        r.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!((blobs, refs), (2, 2));
        assert_eq!(roots, 0, "suspend flush must not write a root snapshot row");
    }

    // Rust-backend ReplService tests: in supported (bun-prototype/macOS)
    // builds spawn_warm_handle refuses the Rust backend (Phase 9), so these
    // run only where Rust is the REPL backend; Bun coverage is the
    // codemode_repl_bun_psychoscript_snapshot_survives_restart test.
    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_persists_across_forget_and_spills() {
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        insert_message(&t.db, "ses_repl_1", "msg_1", 1);
        let r = cell_msg(
            &svc,
            "ses_repl_1",
            Some("msg_1"),
            "r1",
            &rt,
            "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({n: 4})).out; old.length",
            &[],
        );
        assert_eq!(value(&r), json!(20000));
        for i in 2..=(UNLOAD_AFTER_CELLS + 2) {
            let r = cell(
                &svc,
                "ses_repl_1",
                &format!("r{i}"),
                &rt,
                &format!("const v{i} = {i}; v{i}"),
            );
            assert_eq!(value(&r), json!(i));
        }
        assert!(blob_count(&t.db) > 0, "cold bindings spilled to blobs");
        svc.forget("ses_repl_1");
        assert!(!svc.is_warm("ses_repl_1"));
        let r = cell(&svc, "ses_repl_1", "r_after", &rt, "await fn()");
        assert_eq!(value(&r), json!(20005));
        assert!(!svc.is_empty("ses_repl_1", "full:plain"));
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_restart_survival_tempfile_kill_and_inventory_change() {
        // Kill simulation: service A (and every warm actor thread) is dropped
        // entirely; service B opens the same temp-FILE database with a changed
        // tool inventory and must restore bindings from SQLite alone.
        let t = test_db();
        let path = t.db.path.clone();
        let dir = t.dir.path().to_path_buf();
        {
            let svc = ReplService::new(t.db.clone());
            let rt = runtime(false);
            insert_message(&t.db, "ses_repl_1", "msg_1", 1);
            let r = cell_msg(
                &svc,
                "ses_repl_1",
                Some("msg_1"),
                "r1",
                &rt,
                "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({n: 4})).out; globalThis.x = 42; old.length",
                &[],
            );
            assert_eq!(value(&r), json!(20000));
            for i in 2..=(UNLOAD_AFTER_CELLS + 1) {
                let _ = cell(
                    &svc,
                    "ses_repl_1",
                    &format!("r{i}"),
                    &rt,
                    &format!("const v{i} = {i}; v{i}"),
                );
            }
            assert!(blob_count(&t.db) > 0);
            // svc dropped here: warm actors torn down, no flush beyond commits.
        }
        let db_b = Database::open(&path, &dir).expect("reopen db");
        let svc_b = ReplService::new(db_b.clone());
        let rt2 = runtime(true);
        assert!(
            !svc_b.is_empty("ses_repl_1", "full:plain"),
            "row survives kill"
        );
        let r = cell(&svc_b, "ses_repl_1", "rb1", &rt2, "await fn()");
        assert_eq!(
            value(&r),
            json!(20005),
            "closure + spilled binding restored"
        );
        let r = cell(
            &svc_b,
            "ses_repl_1",
            "rb2",
            &rt2,
            "[old.length, (await tools.pong({})).ok, globalThis.x]",
        );
        assert_eq!(
            value(&r),
            json!([20000, true, 42]),
            "new-inventory runtime works"
        );
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_fork_release_revert_and_orphan_gc() {
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        insert_message(&t.db, "ses_repl_1", "msg_1", 1);
        let r = cell_msg(
            &svc,
            "ses_repl_1",
            Some("msg_1"),
            "r1",
            &rt,
            "const old = 'x'.repeat(20000); old.length",
            &[],
        );
        assert_eq!(value(&r), json!(20000));
        for i in 2..=(UNLOAD_AFTER_CELLS + 1) {
            let _ = cell(
                &svc,
                "ses_repl_1",
                &format!("r{i}"),
                &rt,
                &format!("const v{i} = {i}; v{i}"),
            );
        }
        let blobs_before = blob_count(&t.db);
        assert!(blobs_before > 0);
        seed_session(&t.db, "ses_fork");
        svc.fork("ses_repl_1", "ses_fork", Some(1));
        svc.release_session("ses_repl_1");
        let r = cell(&svc, "ses_fork", "rf1", &rt, "old.length");
        assert_eq!(
            value(&r),
            json!(20000),
            "fork owns shared blobs after parent release"
        );
        assert!(blob_count(&t.db) >= 1, "shared blobs not collected");
        // Early fork (before latest visible_seq) starts empty.
        seed_session(&t.db, "ses_early");
        svc.fork("ses_fork", "ses_early", Some(-1));
        assert!(svc.is_empty("ses_early", "full:plain"));
        let r = cell(&svc, "ses_early", "re1", &rt, "typeof old");
        assert_eq!(value(&r), json!("undefined"));
        // Revert past visible_seq deletes row + unreferenced blobs, idempotently.
        svc.release_from("ses_fork", 0);
        svc.release_from("ses_fork", 0);
        assert_eq!(blob_count(&t.db), 0);
        assert!(svc.is_empty("ses_fork", "full:plain"));
        let r = cell(&svc, "ses_fork", "rf2", &rt, "typeof old");
        assert_eq!(value(&r), json!("undefined"));
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_mode_mismatch_and_is_empty_readonly() {
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        insert_message(&t.db, "ses_repl_1", "msg_1", 12);
        let r = cell_msg(
            &svc,
            "ses_repl_1",
            Some("msg_1"),
            "seed",
            &rt,
            "const base = 7; base",
            &[],
        );
        assert_eq!(value(&r), json!(7));
        svc.forget("ses_repl_1");
        assert!(
            svc.is_empty("ses_repl_1", "full:agents"),
            "mode mismatch reads empty"
        );
        let seq: i64 =
            t.db.with(|c| {
                c.query_row(
                    "SELECT visible_seq FROM codemode_repl_session WHERE session_id = 'ses_repl_1'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(seq, 12, "is_empty must not delete or rewind the row");
        let fut = svc.run_cell(
            "ses_repl_1",
            None,
            "a3",
            "full:agents",
            false,
            None,
            rt.clone(),
            "const fresh = 7; [typeof base, fresh]",
            &[],
            None,
        );
        let r = futures::executor::block_on(fut);
        assert_eq!(
            value(&r),
            json!(["undefined", 7]),
            "mode change resets bindings"
        );
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_empty_first_cell_writes_no_row_and_inputs_scoping() {
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        seed_session(&t.db, "ses_empty_skip");
        let r = cell(&svc, "ses_empty_skip", "e1", &rt, "1 + 1");
        assert_eq!(value(&r), json!(2));
        let rows: i64 = t
            .db
            .with(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_empty_skip'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(rows, 0, "zero-binding first cell persists no row");
        let r = cell_msg(
            &svc,
            "ses_empty_skip",
            None,
            "a1",
            &rt,
            "const keep = inputs.text; keep",
            &[("inputs".into(), json!({"text": "hello"}))],
        );
        assert_eq!(value(&r), json!("hello"));
        let r = cell(&svc, "ses_empty_skip", "a2", &rt, "[keep, typeof inputs]");
        assert_eq!(value(&r), json!(["hello", "undefined"]));
        let _ = AtomicBool::new(false);
    }

    #[test]
    fn codemode_repl_needs_empty_notice_truth_table() {
        use serde_json::json as j;
        let notice = Message::Synthetic {
            id: "m1".into(),
            metadata: Some([("notice".into(), j!("repl-reset"))].into_iter().collect()),
            time: Default::default(),
            text: EMPTY_NOTICE.into(),
            description: None,
        };
        assert!(!needs_empty_notice(&[]));
        assert!(!needs_empty_notice(std::slice::from_ref(&notice)));
        // Assistant with completed execute triggers.
        let exec_done = Message::Assistant(Box::new(oc_schema::message::Assistant {
            id: "m2".into(),
            metadata: None,
            time: Default::default(),
            agent: "build".into(),
            model: oc_schema::types::ModelRef {
                provider_id: "p".into(),
                id: "m".into(),
                variant: None,
            },
            content: vec![AssistantContent::Tool {
                id: "c1".into(),
                name: "execute".into(),
                executed: None,
                native: None,
                state: Box::new(ToolState::Completed {
                    input: Default::default(),
                    content: vec![],
                    metadata: None,
                }),
                time: Default::default(),
            }],
            snapshot: None,
            finish: None,
            raw_finish: None,
            native: None,
            cost: None,
            tokens: None,
            error: None,
            retry: None,
        }));
        assert!(needs_empty_notice(std::slice::from_ref(&exec_done)));
        assert!(!needs_empty_notice(&[exec_done, notice]));
    }

    #[test]
    fn codemode_repl_final_schema_has_no_mode_key_or_binding_names() {
        let t = test_db();
        let cols: Vec<String> =
            t.db.with(|c| {
                let mut stmt = c.prepare("PRAGMA table_info(codemode_repl_session)")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .unwrap();
        assert!(
            cols.iter().any(|c| c == "metadata"),
            "metadata column: {cols:?}"
        );
        assert!(
            !cols.iter().any(|c| c == "mode_key"),
            "mode_key dropped: {cols:?}"
        );
        assert!(
            !cols.iter().any(|c| c == "binding_names"),
            "binding_names dropped: {cols:?}"
        );
        for table in ["codemode_repl_blob", "codemode_repl_blob_ref"] {
            let n: i64 = t
                .db
                .with(|c| c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)))
                .unwrap_or(-1);
            assert_eq!(n, 0, "{table} exists and is empty");
        }
    }

    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn codemode_repl_idle_eviction_and_background_markers() {
        let t = test_db();
        let svc = ReplService::new(t.db.clone());
        let rt = runtime(false);
        seed_session(&t.db, "ses_child");
        let fut = svc.run_cell(
            "ses_child",
            None,
            "c1",
            "full:plain",
            true,
            Some("/project\0".into()),
            rt.clone(),
            "const val = 'child'; val",
            &[],
            None,
        );
        assert_eq!(value(&futures::executor::block_on(fut)), json!("child"));
        assert!(svc.is_warm("ses_child"));
        // Non-REPL background marker before any run is not exposed.
        svc.mark_background("ses_child", "non_repl_run");
        assert_eq!(svc.background_runs("ses_child"), Vec::<String>::new());
        svc.unmark_background("non_repl_run");
        let now = now_ms();
        assert_eq!(
            svc.sweep_idle(now + SUBAGENT_IDLE_TTL_MS + 1),
            1,
            "subagent evicted at 5m"
        );
        assert!(!svc.is_warm("ses_child"));
        let r = cell(&svc, "ses_child", "c2", &rt, "val");
        assert_eq!(
            value(&r),
            json!("child"),
            "evicted subagent restores from SQLite"
        );
    }
}
