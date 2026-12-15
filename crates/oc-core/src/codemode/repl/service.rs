//! Suspended-run bookkeeping, idle sweeping and release/fork operations
//! for [`ReplService`] (extracted from `repl.rs`; behavior-neutral relocation).

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::Connection;

use super::store::{self, delete_persisted_deferred, forget_handle, load_row, load_row_db};
use super::util::bun_build_id;
use super::{IDLE_TTL_MS, ReplService, RunContext, SUBAGENT_IDLE_TTL_MS, build_id};
use oc_codemode::codemode::CodeMode;

impl ReplService {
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
                drop(st);
                store::flush_pending_blob_deletes(&self.db, entry);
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
    /// Blob deletion defers while sibling cells are live on the entry
    /// (upstream `pendingCleanup`); flushed when the last run settles.
    pub fn release_session(&self, session_id: &str) {
        let entry = self.entries.lock().get(session_id).cloned();
        self.forget(session_id);
        let session_id = session_id.to_string();
        let _ = self.db.immediate(|c| {
            delete_persisted_deferred(c, entry.as_deref(), &session_id)
                .map_err(|e| anyhow::anyhow!(e))
        });
    }

    pub fn release_session_in_tx(&self, conn: &Connection, session_id: &str) -> Result<(), String> {
        let entry = self.entries.lock().get(session_id).cloned();
        delete_persisted_deferred(conn, entry.as_deref(), session_id)
    }

    /// Drops persisted state when its latest cell is at or after `seq`.
    pub fn release_from(&self, session_id: &str, seq: i64) {
        let entry = self.entries.lock().get(session_id).cloned();
        self.forget(session_id);
        let session_id = session_id.to_string();
        let _ = self.db.immediate(|c| {
            let row = load_row(c, &session_id).map_err(|e| anyhow::anyhow!(e))?;
            if let Some(row) = row
                && row.visible_seq >= seq
            {
                delete_persisted_deferred(c, entry.as_deref(), &session_id)
                    .map_err(|e| anyhow::anyhow!(e))?;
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
            let entry = self.entries.lock().get(session_id).cloned();
            delete_persisted_deferred(conn, entry.as_deref(), session_id)?;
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
