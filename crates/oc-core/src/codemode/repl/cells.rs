//! Running cells: spawning and acquiring handles, evaluation, and committing results.

use std::collections::HashSet;
use std::sync::Arc;

use oc_codemode::codemode::{CodeMode, ExecResult, ExecutionBackend};
use oc_codemode::repl::{CellOutcome, SessionStore, is_untouched_global_this};
use rusqlite::{OptionalExtension, params};
use serde_json::Value as Json;
use tokio_util::sync::CancellationToken;

use super::{
    Entry, EntryState, ReplService, UNLOAD_AFTER_CELLS, UNLOAD_IMMEDIATE_SIZE_HINT, build_id_for,
    decompress, now_ms,
};
use crate::codemode::repl::WarmHandle;
use crate::codemode::repl::store::{
    TrackedStore, delete_persisted_deferred, forget_handle, format_matches_backend, load_row_db,
    save_row_in_tx, spawn_warm_handle,
};

impl ReplService {
    /// Spawns (or restores) the warm handle for `st` using `runtime`.
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_locked(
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
                            delete_persisted_deferred(c, Some(entry), &sid)
                                .map_err(|e| anyhow::anyhow!(e))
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
        let handle = Arc::new(spawn_warm_handle(
            runtime,
            session_id,
            spawn_restore,
            entry.cancel.clone(),
        )?);
        if let Some(row) = load_row_db(&self.db, session_id) {
            st.max_visible_seq = st.max_visible_seq.max(row.visible_seq);
        }
        if was_restore {
            st.persisted = true;
        }
        st.store = Some(store.clone());
        st.backend = backend;
        st.handle = Some(handle.clone());
        entry.publish_handle(Some(handle), Some(store));
        st.runtime_id = runtime_id;
        st.mode_key = mode_key.to_string();
        Ok(())
    }

    /// Runs one REPL cell end to end: ensure warm session (restore/transfer),
    /// evaluate, spill cold bindings, persist the root snapshot.
    // reason: each parameter is an independent input; a parameter struct would only rename them.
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

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_cell_blocking(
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
        let backend = runtime.backend();
        entry.active_runs.lock().insert(run_id.to_string());
        let mut captured_epoch = 0;
        let handle = {
            let mut st = entry.state.lock();
            let active_before = !st.active_runs.is_empty();
            st.busy = true;
            st.active_runs.insert(run_id.to_string());
            if location_key.is_some() {
                st.location = location_key;
            }
            st.subagent = subagent;
            if active_before && (st.runtime_id != runtime_id || st.mode_key != mode_key) {
                Err("A Code Mode REPL cannot change runtime while a cell is active.".to_string())
            } else {
                let acquired =
                    self.acquire_handle(entry, &mut st, session_id, runtime, runtime_id, mode_key);
                captured_epoch = st.epoch;
                acquired.map(|()| st.handle.as_ref().expect("acquired handle").clone())
            }
        };
        let outcome = handle.as_ref().map_err(Clone::clone).and_then(|handle| {
            self.eval_run(
                handle,
                session_id,
                run_id,
                code,
                bindings,
                entry.cancel.clone(),
                mode_key,
                backend,
            )
        });
        let mut st = entry.state.lock();
        st.active_runs.remove(run_id);
        entry.active_runs.lock().remove(run_id);
        st.busy = !st.active_runs.is_empty();
        st.last_used_ms = now_ms();
        let result = match outcome {
            Ok(outcome) if st.active_runs.is_empty() => self.commit_outcome(
                entry,
                &mut st,
                session_id,
                message_id,
                outcome,
                cancel,
                captured_epoch,
            ),
            Ok(outcome) => outcome.result,
            Err(error) => {
                if st.active_runs.is_empty()
                    && let Some(handle) = st.handle.take()
                {
                    entry.publish_handle(None, None);
                    st.store = None;
                    forget_handle(handle, entry.cancel.clone());
                }
                ExecResult::Failure {
                    error: oc_codemode::interp::errors::Diagnostic::new(
                        oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                        error,
                    ),
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                }
            }
        };
        drop(st);
        if entry.active_runs.lock().is_empty() {
            super::store::flush_pending_blob_deletes(&self.db, entry);
        }
        result
    }

    pub(super) fn acquire_handle(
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
            entry.publish_handle(None, None);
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
                                    let handle = Arc::new(handle);
                                    st.backend = (*runtime).backend();
                                    st.handle = Some(handle.clone());
                                    st.store = Some(store.clone());
                                    st.runtime_id = runtime_id;
                                    entry.publish_handle(Some(handle), Some(store));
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

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn eval_run(
        &self,
        handle: &WarmHandle,
        session_id: &str,
        run_id: &str,
        code: &str,
        bindings: &[(String, Json)],
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        mode_key: &str,
        backend: ExecutionBackend,
    ) -> Result<CellOutcome, String> {
        if let Some(saved) =
            crate::codemode::repl::store::suspended_run_db(&self.db, session_id, run_id)
        {
            if saved.mode_key != mode_key || saved.build != build_id_for(backend) {
                // Upstream `discard`: tell the worker this run is dropped before its row goes.
                let _ = handle.drop_resumed(run_id, Some(&saved.snapshot), cancelled.clone());
                let _ = self.db.immediate(|conn| {
                    crate::codemode::repl::store::delete_suspended_run_in_tx(
                        conn, session_id, run_id,
                    )
                    .map_err(|e| anyhow::anyhow!(e))
                });
                return Err(
                    "Saved Code Mode continuation no longer matches the active runtime."
                        .to_string(),
                );
            }
            // Bun resumes the psychoscript continuation in place. The Rust
            // backend replays: this handle was spawned from the last committed
            // snapshot (pre-cell state), so re-running the cell source
            // re-declares its top-level names (the actor's redeclaration
            // pre-pass clears them) and re-crosses the host call that was in
            // flight at suspend. Pre-await mutations by the suspended cell are
            // not preserved (documented narrowing vs Bun continuations).
            let (result, bindings) = match handle {
                #[cfg(all(
                    feature = "bun-prototype",
                    any(target_os = "macos", target_os = "linux")
                ))]
                WarmHandle::Bun(_) => (
                    handle.resume(run_id, &saved.snapshot, cancelled.clone())?,
                    handle.bindings(cancelled.clone())?,
                ),
                _ => {
                    let outcome = handle.eval_cell(run_id, code, bindings, cancelled.clone())?;
                    (outcome.result, outcome.bindings)
                }
            };
            self.db
                .immediate(|conn| {
                    crate::codemode::repl::store::delete_suspended_run_in_tx(
                        conn, session_id, run_id,
                    )
                    .map_err(|e| anyhow::anyhow!(e))
                })
                .map_err(|e| e.to_string())?;
            return Ok(CellOutcome {
                cell_counter: bindings
                    .iter()
                    .map(|binding| binding.last_cell)
                    .max()
                    .unwrap_or(0),
                bindings,
                result,
            });
        }
        handle.eval_cell(run_id, code, bindings, cancelled)
    }

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_outcome(
        &self,
        entry: &Entry,
        st: &mut EntryState,
        session_id: &str,
        message_id: Option<&str>,
        outcome: CellOutcome,
        _cancel: Option<CancellationToken>,
        captured_epoch: u64,
    ) -> ExecResult {
        let result = outcome.result;
        // Upstream commit guard: a `forget` (or sibling blob failure) bumped the epoch
        // while this cell ran — its snapshot must not overwrite the newer state.
        if st.epoch != captured_epoch {
            return result;
        }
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
            // Upstream blob-failure invalidation: bump the epoch so sibling in-flight
            // commits cannot persist over the failed spill.
            st.epoch += 1;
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
                // Blob-failure invalidation (upstream `lock.epoch` bump on blob
                // write failure): a failed flush inside the save transaction must
                // invalidate sibling commits captured under the older epoch, the
                // same as the unload-failure path above. Staged blobs stay pending
                // so the next commit retries the flush (upstream cache-unknown
                // invalidation re-queries/re-spills rather than dropping bytes,
                // which would leave dangling blob refs).
                st.epoch += 1;
                tracing::warn!(
                    sessionID = session_id,
                    "failed to persist Code Mode REPL snapshot: {e}"
                );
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
