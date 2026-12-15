//! Bun-backed REPL session handle: psychoscript suspend/resume over the
//! worker protocol (extracted from `repl.rs`; re-exported at `crate::repl::`).

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use std::collections::{HashMap, HashSet};
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use std::sync::Arc;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use std::sync::atomic::AtomicBool;

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use parking_lot::Mutex;

use super::BindingInfo;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use super::actor::bun_bindings;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use super::repl_hash;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use super::snapshot::is_suspended_session;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use crate::bun_backend::SessionOp;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use crate::codemode::{CodeMode, ExecResult};
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use serde_json::Value as Json;

/// One resumed sibling program as reported by the worker.
#[derive(Clone, Debug)]
pub struct ResumedProgram {
    pub run_id: String,
}

/// Outcome of a Bun suspend: the snapshot bytes plus every run the snapshot
/// contains (co-suspended siblings included).
#[derive(Clone)]
pub struct SuspendOutcome {
    pub snapshot: Vec<u8>,
    pub runs: Vec<String>,
    pub bindings: Vec<BindingInfo>,
}

/// Handle to a Bun-worker REPL session (leaf-1.2.3). The worker process holds
/// the psychoscript session keyed by `session_id` in this handle; the handle
/// mirrors upstream's consumed-hash set and pre-dropped-run registry.
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
pub struct BunReplSession {
    pub(super) runtime: CodeMode,
    session_id: String,
    consumed: Mutex<std::collections::HashSet<String>>,
    dropped: Mutex<HashMap<String, HashSet<String>>>,
}

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
impl BunReplSession {
    pub fn new(runtime: CodeMode, session_id: &str) -> BunReplSession {
        BunReplSession {
            runtime,
            session_id: session_id.to_string(),
            consumed: Mutex::new(HashSet::new()),
            dropped: Mutex::new(HashMap::new()),
        }
    }

    fn run_op(
        &self,
        op: &str,
        run_id: Option<&str>,
        code: &str,
        cancelled: Arc<AtomicBool>,
        snapshot: Option<Vec<u8>>,
        names: Option<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let sop = SessionOp {
            op: Some(op.to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: run_id.map(String::from),
            snapshot,
            names,
        };
        let result = crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            Vec::new(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        );
        match result {
            ExecResult::Success { value, .. } => Ok(value),
            ExecResult::Failure { error, .. } => Err(error.message),
        }
    }

    /// Runs one cell on the worker session.
    pub fn eval_cell(
        &self,
        run_id: &str,
        code: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<ExecResult, String> {
        self.eval_cell_with_bindings(run_id, code, cancelled, &[])
    }

    /// Runs one cell with per-cell bindings (upstream `inputs` scoping):
    /// they ride as custom globals, visible only during this cell.
    pub fn eval_cell_with_bindings(
        &self,
        run_id: &str,
        code: &str,
        cancelled: Arc<AtomicBool>,
        bindings: &[(String, Json)],
    ) -> Result<ExecResult, String> {
        let sop = SessionOp {
            op: Some("cell".to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: Some(run_id.to_string()),
            snapshot: None,
            names: None,
        };
        Ok(crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            bindings.to_vec(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        ))
    }

    fn run_op_outcome(
        &self,
        op: &str,
        run_id: Option<&str>,
        code: &str,
        cancelled: Arc<AtomicBool>,
        snapshot: Option<Vec<u8>>,
        names: Option<Vec<String>>,
    ) -> Result<ExecResult, String> {
        let sop = SessionOp {
            op: Some(op.to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: run_id.map(String::from),
            snapshot,
            names,
        };
        Ok(crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            Vec::new(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        ))
    }

    pub fn bindings(&self, cancelled: Arc<AtomicBool>) -> Result<Vec<BindingInfo>, String> {
        let outcome = self.run_op_outcome("bindings", None, "", cancelled, None, None)?;
        let text = match &outcome {
            ExecResult::Success { value, .. } => value.clone(),
            ExecResult::Failure { error, .. } => return Err(error.message.clone()),
        };
        Ok(bun_bindings(&text))
    }

    /// Spills named bindings to the store; returns (name, hash) pairs.
    pub fn unload(
        &self,
        names: &[String],
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<(String, String)>, String> {
        let value = self.run_op("unload", None, "", cancelled, None, Some(names.to_vec()))?;
        let Some(keys) = value.get("keys").and_then(|v| v.as_array()) else {
            return Err("Bun unload returned no keys".into());
        };
        let names_out: Vec<String> = value
            .get("unloaded")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        Ok(names_out
            .into_iter()
            .zip(keys.iter().filter_map(|v| v.as_str().map(String::from)))
            .collect())
    }

    /// Idle snapshot (root) of the whole session.
    pub fn save(&self, cancelled: Arc<AtomicBool>) -> Result<Vec<u8>, String> {
        let value = self.run_op("save", None, "", cancelled, None, None)?;
        let bytes: Vec<u8> = value
            .get("snapshot")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default();
        if bytes.is_empty() {
            return Err("Bun save returned no snapshot".into());
        }
        Ok(bytes)
    }

    /// Restores an idle snapshot into the worker session.
    pub fn restore(
        &self,
        bytes: &[u8],
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<BindingInfo>, String> {
        let value = self.run_op("restore", None, "", cancelled, Some(bytes.to_vec()), None)?;
        Ok(bun_bindings(
            value.get("bindings").unwrap_or(&serde_json::Value::Null),
        ))
    }

    /// Suspends the running cell `run_id` (and every co-active sibling):
    /// returns one snapshot shared by all runs it contains.
    pub fn suspend(
        &self,
        run_id: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<SuspendOutcome, String> {
        let value = self.run_op("suspend", Some(run_id), "", cancelled, None, None)?;
        if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Bun suspend failed")
                .to_string());
        }
        let snapshot: Vec<u8> = value
            .get("snapshot")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default();
        let runs: Vec<String> = value
            .get("runs")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        Ok(SuspendOutcome {
            snapshot,
            runs,
            bindings: bun_bindings(value.get("bindings").unwrap_or(&serde_json::Value::Null)),
        })
    }

    /// Resumes one run from a suspended snapshot. Dedupes by snapshot hash:
    /// a second resume of the same bytes fails (upstream `consumedHashes`),
    /// and runs pre-discarded via [`drop_resumed`] are honored.
    pub fn resume(
        &self,
        run_id: &str,
        snapshot: &[u8],
        cancelled: Arc<AtomicBool>,
    ) -> Result<ExecResult, String> {
        let hash = repl_hash(snapshot);
        let result = self.run_op_outcome(
            "resume",
            Some(run_id),
            "",
            cancelled,
            Some(snapshot.to_vec()),
            None,
        );
        self.consumed.lock().insert(hash);
        match result {
            Ok(v) => Ok(v),
            Err(e) => Err(e),
        }
    }

    /// Cancels exactly one resumed/live sibling program (upstream `dropResumed`).
    pub fn drop_resumed(
        &self,
        run_id: &str,
        snapshot: Option<&[u8]>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(), String> {
        if let Some(bytes) = snapshot
            && is_suspended_session(bytes)
        {
            let hash = repl_hash(bytes);
            if !self.consumed.lock().contains(&hash) {
                self.dropped
                    .lock()
                    .entry(hash)
                    .or_default()
                    .insert(run_id.to_string());
            }
        }
        self.run_op(
            "drop",
            Some(run_id),
            "",
            cancelled,
            snapshot.map(|b| b.to_vec()),
            None,
        )?;
        Ok(())
    }

    /// Forgets the worker session entirely.
    pub fn forget(&self, cancelled: Arc<AtomicBool>) -> Result<(), String> {
        self.run_op("forget", None, "", cancelled, None, None)?;
        Ok(())
    }
}
