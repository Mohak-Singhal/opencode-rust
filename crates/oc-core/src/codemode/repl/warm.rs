//! Warm per-session interpreter handles over either backend (split from
//! `repl` for size): the Rust actor handle and the Bun pinned-worker
//! psychoscript session share the cell/commit surface the service drives.

use std::sync::Arc;

use serde_json::Value as Json;

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use oc_codemode::codemode::ExecResult;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use oc_codemode::repl::BunReplSession;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
use oc_codemode::repl::SuspendOutcome;
use oc_codemode::repl::{BindingInfo, CellOutcome, ReplSessionHandle, SessionStore};

pub(super) enum WarmHandle {
    Rust(ReplSessionHandle),
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    Bun(Box<BunReplSession>),
}

impl WarmHandle {
    pub(super) fn eval_cell(
        &self,
        _run_id: &str,
        code: &str,
        bindings: &[(String, Json)],
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<CellOutcome, String> {
        match self {
            WarmHandle::Rust(handle) => handle.eval_cell(code, bindings),
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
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

    pub(super) fn unload(
        &self,
        names: &[String],
        _store: Arc<dyn SessionStore>,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<(String, String)>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.unload(names, _store),
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
            WarmHandle::Bun(session) => session.unload(names, _cancelled),
        }
    }

    pub(super) fn bindings(
        &self,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<BindingInfo>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.bindings(),
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
            WarmHandle::Bun(session) => session.bindings(_cancelled),
        }
    }

    pub(super) fn snapshot(
        &self,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<u8>, String> {
        match self {
            WarmHandle::Rust(handle) => handle.snapshot(),
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
            WarmHandle::Bun(session) => session.save(_cancelled),
        }
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(super) fn suspend(
        &self,
        run_id: &str,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<SuspendOutcome, String> {
        match self {
            WarmHandle::Bun(session) => session.suspend(run_id, cancelled),
            WarmHandle::Rust(_) => {
                Err("mid-cell Code Mode suspension requires the Bun backend".into())
            }
        }
    }

    /// Bun continuation resume. The Rust backend replays instead (see
    /// `eval_run`), so this exists only where the Bun variant does.
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(super) fn resume(
        &self,
        _run_id: &str,
        _snapshot: &[u8],
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<ExecResult, String> {
        match self {
            WarmHandle::Rust(_) => Err("mid-cell Code Mode resume requires the Bun backend".into()),
            WarmHandle::Bun(session) => session.resume(_run_id, _snapshot, _cancelled),
        }
    }

    /// Pre-discards one run of a suspended snapshot (upstream `dropResumed`): the worker records
    /// the run as dropped for that snapshot hash so a later sibling resume skips it. The Rust
    /// backend holds no suspended programs, so this is a no-op there.
    pub(super) fn drop_resumed(
        &self,
        _run_id: &str,
        _snapshot: Option<&[u8]>,
        _cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), String> {
        match self {
            WarmHandle::Rust(_) => Ok(()),
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
            WarmHandle::Bun(session) => session.drop_resumed(_run_id, _snapshot, _cancelled),
        }
    }
}
