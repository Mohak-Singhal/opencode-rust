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
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

use oc_codemode::codemode::{CodeMode, ExecutionBackend};
use oc_schema::message::{AssistantContent, CompactionStatus, Message, ToolState};
use oc_storage::Database;

mod cells;
mod store;

pub use store::{RunContext, SuspendedRun};
pub use store::{SessionRow, TrackedStore, delete_persisted_in_tx};
use store::{forget_handle, load_row, load_row_db};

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
mod warm;

use warm::WarmHandle;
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
// Service
// ---------------------------------------------------------------------------

struct EntryState {
    handle: Option<Arc<WarmHandle>>,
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
    /// Invalidated by `forget` and blob failures (upstream entry epoch): a cell that
    /// captured an older epoch must not persist its commit.
    epoch: u64,
}

struct Entry {
    state: Mutex<EntryState>,
    /// Separate from `state`: evaluation holds that mutex while the Bun worker is running, but a handoff must be
    /// able to address the same pinned worker concurrently with the in-flight cell.
    live_handle: Mutex<Option<Arc<WarmHandle>>>,
    live_store: Mutex<Option<Arc<TrackedStore>>>,
    active_runs: Mutex<HashSet<String>>,
    // Read only by the Bun-backend suspend path; kept (unused) in other builds so the entry layout is uniform.
    #[cfg_attr(
        not(all(feature = "bun-prototype", target_os = "macos")),
        allow(dead_code)
    )]
    suspend_lock: Mutex<()>,
    /// Caller-owned cancellation flag for the warm actor (execute_in sets it).
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Entry {
    fn new() -> Entry {
        Entry {
            live_handle: Mutex::new(None),
            live_store: Mutex::new(None),
            active_runs: Mutex::new(HashSet::new()),
            suspend_lock: Mutex::new(()),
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
                epoch: 0,
            }),
        }
    }
}

impl Entry {
    fn publish_handle(&self, handle: Option<Arc<WarmHandle>>, store: Option<Arc<TrackedStore>>) {
        *self.live_handle.lock() = handle;
        *self.live_store.lock() = store;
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
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Entry::new()))
            .clone()
    }

    /// Suspends every in-flight Bun-backed REPL run and persists the resulting shared snapshot per run ID. Returns
    /// the number of durable run continuations written. The Rust interpreter deliberately reports no resumable runs.
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    pub async fn suspend_all(self: &Arc<Self>, budget: std::time::Duration) -> usize {
        let deadline = tokio::time::Instant::now() + budget;
        let entries: Vec<(String, Arc<Entry>)> = self
            .entries
            .lock()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let mut tasks = Vec::new();
        let mut cancel_on_timeout = Vec::new();
        for (session_id, entry) in entries {
            // One suspend operation snapshots all co-active runs for this REPL entry.
            if let Some(run_id) = entry.active_runs.lock().iter().next().cloned() {
                let service = self.clone();
                let entry = entry.clone();
                cancel_on_timeout.push(entry.clone());
                let session_id = session_id.clone();
                tasks.push(tokio::task::spawn_blocking(move || {
                    service.suspend_run_blocking(&entry, &session_id, &run_id, deadline)
                }));
            }
        }
        match tokio::time::timeout_at(deadline, futures::future::join_all(&mut tasks)).await {
            Ok(results) => results
                .into_iter()
                .filter_map(Result::ok)
                .filter_map(Result::ok)
                .sum(),
            Err(_) => {
                for entry in cancel_on_timeout {
                    entry
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                0
            }
        }
    }

    /// Non-Bun builds cannot resume a suspended interpreter stack; they keep the default unsupported behavior.
    #[cfg(not(all(feature = "bun-prototype", target_os = "macos")))]
    pub async fn suspend_all(self: &Arc<Self>, _budget: std::time::Duration) -> usize {
        0
    }

    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    fn suspend_run_blocking(
        &self,
        entry: &Entry,
        session_id: &str,
        run_id: &str,
        deadline: tokio::time::Instant,
    ) -> Result<usize, String> {
        let _suspend = entry.suspend_lock.lock();
        if !entry.active_runs.lock().contains(run_id) {
            return Ok(0);
        }
        let handle = entry
            .live_handle
            .lock()
            .clone()
            .ok_or_else(|| "REPL has no live handle to suspend".to_string())?;
        if !matches!(handle.as_ref(), WarmHandle::Bun(_)) {
            return Err("mid-cell Code Mode suspension requires the Bun backend".into());
        }
        let store = entry.live_store.lock().clone();
        let outcome = handle.suspend(run_id, entry.cancel.clone())?;
        if tokio::time::Instant::now() >= deadline {
            return Ok(0);
        }
        if !oc_codemode::repl::is_suspended_session(&outcome.snapshot) {
            return Err("Bun returned a non-suspended Code Mode snapshot".into());
        }
        let runs: Vec<String> = outcome
            .runs
            .into_iter()
            .filter(|id| !id.is_empty())
            .collect();
        if runs.is_empty() {
            return Err("Bun suspended snapshot did not contain a run ID".into());
        }
        let state = entry.state.lock();
        let mode_key = state.mode_key.clone();
        let build = build_id_for(state.backend);
        drop(state);
        let staged = store
            .as_ref()
            .map(|store| {
                let live: HashSet<String> = outcome
                    .bindings
                    .iter()
                    .filter_map(|binding| binding.store_key.clone())
                    .collect();
                store.staged_live(&live)
            })
            .unwrap_or_default();
        let snapshot = outcome.snapshot;
        self.db
            .immediate(|conn| {
                if tokio::time::Instant::now() >= deadline {
                    anyhow::bail!("Code Mode handoff snapshot budget elapsed");
                }
                if store.is_some() {
                    flush_suspended_blobs_in_tx(conn, session_id, &staged)
                        .map_err(|e| anyhow::anyhow!(e))?;
                }
                store::save_suspended_runs_in_tx(
                    conn,
                    session_id,
                    &runs,
                    &snapshot,
                    &mode_key,
                    &build,
                    now_ms(),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(runs.len())
    }

    /// Whether this session has a durable Code Mode continuation for restart recovery.
    pub fn has_suspended_session(&self, session_id: &str) -> bool {
        !store::suspended_runs_for_session_db(&self.db, session_id).is_empty()
    }

    pub fn has_suspended_run(&self, session_id: &str, run_id: &str) -> bool {
        store::suspended_run_db(&self.db, session_id, run_id).is_some()
    }

    pub fn run_context(&self, session_id: &str, run_id: &str) -> Option<RunContext> {
        store::run_context_db(&self.db, session_id, run_id)
    }

    pub fn save_run_context(
        &self,
        session_id: &str,
        run_id: &str,
        tool_call_id: &str,
        message_id: &str,
        code: &str,
    ) -> Result<(), String> {
        self.db
            .immediate(|conn| {
                store::save_run_context_in_tx(
                    conn,
                    session_id,
                    run_id,
                    tool_call_id,
                    message_id,
                    code,
                )
                .map_err(|error| anyhow::anyhow!(error))
            })
            .map_err(|error| error.to_string())
    }

    pub fn delete_run_context(&self, session_id: &str, run_id: &str) -> Result<(), String> {
        self.db
            .immediate(|conn| {
                store::delete_run_context_in_tx(conn, session_id, run_id)
                    .map_err(|error| anyhow::anyhow!(error))
            })
            .map_err(|error| error.to_string())
    }

    /// Pre-discards one run of a saved suspended snapshot before a sibling resumes
    /// (upstream `dropResumed`): ensures the warm handle exists, then records the run as
    /// dropped for that snapshot in the worker. Best-effort when no saved run exists.
    pub async fn drop_resumed(
        self: &Arc<Self>,
        session_id: &str,
        run_id: &str,
        mode_key: &str,
        runtime: Arc<CodeMode>,
    ) -> Result<(), String> {
        let service = self.clone();
        let session_id = session_id.to_string();
        let run_id = run_id.to_string();
        let mode_key = mode_key.to_string();
        tokio::task::spawn_blocking(move || {
            let runtime_id = Arc::as_ptr(&runtime) as usize;
            let entry = service.entry(&session_id);
            let handle = {
                let mut st = entry.state.lock();
                service.acquire_handle(
                    &entry,
                    &mut st,
                    &session_id,
                    runtime,
                    runtime_id,
                    &mode_key,
                )?;
                st.handle
                    .clone()
                    .ok_or_else(|| "REPL handle missing after acquire".to_string())?
            };
            let snapshot = store::suspended_run_db(&service.db, &session_id, &run_id)
                .map(|saved| saved.snapshot);
            handle.drop_resumed(&run_id, snapshot.as_deref(), entry.cancel.clone())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub fn discard_suspended_run(&self, session_id: &str, run_id: &str) -> Result<(), String> {
        self.db
            .immediate(|conn| {
                store::delete_suspended_run_in_tx(conn, session_id, run_id)
                    .map_err(|error| anyhow::anyhow!(error))?;
                store::delete_run_context_in_tx(conn, session_id, run_id)
                    .map_err(|error| anyhow::anyhow!(error))
            })
            .map_err(|error| error.to_string())
    }

    /// Discards all saved continuations for a session when a planned handoff fails.
    pub fn discard_suspended_session(&self, session_id: &str) -> Result<(), String> {
        self.db
            .immediate(|conn| {
                store::delete_suspended_session_in_tx(conn, session_id)
                    .map_err(|e| anyhow::anyhow!(e))
            })
            .map_err(|e| e.to_string())
    }

    pub fn discard_all_suspended(&self) -> Result<(), String> {
        self.db
            .immediate(|conn| {
                conn.execute("DELETE FROM codemode_repl_suspended_run", [])
                    .map_err(|e| anyhow::anyhow!(e))?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    /// Pure read-only emptiness check (upstream `isEmpty`): never deletes;
    /// a mode/build mismatch reads as empty and is cleared lazily on next cell.
    pub fn is_empty(&self, session_id: &str, expected_mode_key: &str) -> bool {
        if let Some(entry) = self.entries.lock().get(session_id).cloned() {
            let st = entry.state.lock();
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
        if let Some(entry) = self.entries.lock().remove(session_id) {
            // Upstream `forget`: bump the epoch so a cell still in flight cannot persist
            // its commit over the forgotten state when it lands.
            let handle = {
                let mut st = entry.state.lock();
                st.epoch += 1;
                st.handle.take()
            };
            if let Some(handle) = handle {
                forget_handle(handle, entry.cancel.clone());
            }
        }
        self.background.lock().remove(session_id);
    }

    /// Evicts idle warm entries tagged with `location` (directory + workspace key).
    /// `location_key` is the bare directory: entries are tagged `"<directory>\0<workspace>"`, so a
    /// directory matches itself and every workspace suffix under it (upstream `forgetLocation`).
    pub fn forget_location(&self, location_key: &str) -> usize {
        let mut evicted = 0;
        let mut map = self.entries.lock();
        map.retain(|_, entry| {
            let mut st = entry.state.lock();
            let hit = st.location.as_deref().is_some_and(|loc| {
                loc == location_key || loc.starts_with(&format!("{location_key}\0"))
            }) && !st.busy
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
        match self.entries.lock().get(session_id) {
            Some(entry) => entry.state.lock().handle.is_some(),
            None => false,
        }
    }

    /// Evicts idle warm entries past their TTL (subagent entries age faster).
    pub fn sweep_idle(&self, now_ms: i64) -> usize {
        let mut evicted = 0;
        let mut map = self.entries.lock();
        map.retain(|_, entry| {
            let mut st = entry.state.lock();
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
            .get(session_id)
            .map(|entry| {
                let st = entry.state.lock();
                st.busy || st.active_runs.contains(run_id)
            })
            .unwrap_or(false);
        if live {
            self.background
                .lock()
                .entry(session_id.to_string())
                .or_default()
                .insert(run_id.to_string());
            self.pending_background.lock().remove(run_id);
        } else {
            self.pending_background.lock().insert(run_id.to_string());
        }
    }

    pub fn unmark_background(&self, run_id: &str) {
        self.pending_background.lock().remove(run_id);
    }

    pub fn background_runs(&self, session_id: &str) -> Vec<String> {
        let mut out = HashSet::new();
        if let Some(set) = self.background.lock().get(session_id) {
            out.extend(set.iter().cloned());
        }
        let pending = self.pending_background.lock();
        if let Some(entry) = self.entries.lock().get(session_id) {
            let st = entry.state.lock();
            for run in &st.active_runs {
                if pending.contains(run) {
                    out.insert(run.clone());
                }
            }
        }
        out.into_iter().collect()
    }

    pub fn active_runs(&self, session_id: &str, run_id: Option<&str>) -> Vec<String> {
        let Some(entry) = self.entries.lock().get(session_id).cloned() else {
            return Vec::new();
        };
        let st = entry.state.lock();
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
            store::fork_in_tx(c, &source_id, &target_id, through).map_err(|e| anyhow::anyhow!(e))
        });
    }

    pub fn fork_in_tx(
        &self,
        conn: &Connection,
        source_id: &str,
        target_id: &str,
        through_seq: i64,
    ) -> Result<(), String> {
        store::fork_in_tx(conn, source_id, target_id, through_seq)
    }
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
mod tests;
