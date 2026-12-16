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

use oc_storage::Database;

mod cells;
mod entry;
mod service;
mod suspend;
mod util;
mod warm;

use entry::{Entry, EntryState};
pub use suspend::{SuspendGate, flush_suspended_blobs_in_tx, needs_empty_notice};
pub use util::{build_id, build_id_for, mode_key};
use util::{compress, decompress, now_ms};
use warm::WarmHandle;
mod store;

use store::load_row_db;
pub use store::{RunContext, SuspendedRun};
pub use store::{SessionRow, TrackedStore, delete_persisted_in_tx};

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

    /// Suspends every in-flight REPL run and persists a resumable continuation per run ID. Returns
    /// the number of durable run continuations written. Bun-backed runs persist a psychoscript
    /// continuation snapshot; Rust-backend runs persist the last committed snapshot and resume by
    /// replaying the cell source on it (see `suspend_run_blocking`).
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
        #[cfg(all(
            feature = "bun-prototype",
            any(target_os = "macos", target_os = "linux")
        ))]
        if matches!(handle.as_ref(), WarmHandle::Bun(_)) {
            return self.suspend_bun_run_blocking(entry, session_id, run_id, deadline, &handle);
        }
        self.suspend_rust_run_blocking(entry, session_id, run_id, deadline, &handle)
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    fn suspend_bun_run_blocking(
        &self,
        entry: &Entry,
        session_id: &str,
        run_id: &str,
        deadline: tokio::time::Instant,
        handle: &Arc<WarmHandle>,
    ) -> Result<usize, String> {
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

    /// Rust-backend replay suspension: cancel the in-flight cell (the runner
    /// aborts via `stop_requested` checks and host-wait wakeups), drain the
    /// actor with a snapshot round-trip, then persist the last committed
    /// snapshot as the continuation. Resume replays the cell source on a
    /// handle restored from that committed snapshot (see `eval_run`), so
    /// pre-await mutations by the suspended cell are not preserved — the
    /// documented narrowing vs Bun continuations. Only attempted when the
    /// entry has exactly one active run (the actor serializes cells; with
    /// queued runs the snapshot would not identify the running cell).
    fn suspend_rust_run_blocking(
        &self,
        entry: &Entry,
        session_id: &str,
        run_id: &str,
        deadline: tokio::time::Instant,
        handle: &Arc<WarmHandle>,
    ) -> Result<usize, String> {
        if entry.active_runs.lock().len() != 1 {
            return Ok(0);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(0);
        }
        entry
            .cancel
            .store(true, std::sync::atomic::Ordering::Release);
        // Queued behind the cancelled eval on the actor: returns once the
        // eval has aborted and the actor is idle again (mid-cell state is
        // drained but discarded; resume replays from committed state).
        let _drained = handle.snapshot(entry.cancel.clone())?;
        if tokio::time::Instant::now() >= deadline {
            return Ok(0);
        }
        let state = entry.state.lock();
        let mode_key = state.mode_key.clone();
        let build = build_id_for(state.backend);
        drop(state);
        let snapshot = match load_row_db(&self.db, session_id) {
            Some(row) => decompress(&row.root_blob).unwrap_or_default(),
            None => Vec::new(),
        };
        self.db
            .immediate(|conn| {
                if tokio::time::Instant::now() >= deadline {
                    anyhow::bail!("Code Mode handoff snapshot budget elapsed");
                }
                store::save_suspended_runs_in_tx(
                    conn,
                    session_id,
                    &[run_id.to_string()],
                    &snapshot,
                    &mode_key,
                    &build,
                    now_ms(),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(1)
    }
}

// ---------------------------------------------------------------------------
// Suspend bookkeeping (leaf-1.2.3): pure state mirroring upstream repl.ts
// suspendEntryOnce/flushSuspendedOnce/resume/dropResumed registries. The
// snapshot payloads themselves are produced by the Bun psychoscript worker
// (see oc-codemode::repl::BunReplSession); this layer owns dedupe hashes,
// pre-discarded runs, and the staged-blob flush transaction shape.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
