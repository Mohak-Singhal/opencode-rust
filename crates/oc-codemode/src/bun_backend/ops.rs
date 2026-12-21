//! Execution entry points: one-shot runs, REPL session operations, and the request loop that serves a worker's tool,
//! extension, and suspend messages until it returns a result.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use tokio::runtime::Handle;

use super::process::{spawn_worker, take_reusable_worker, worker_cpu_limit_seconds, worker_rusage};
use super::wire::{b64_encode, decode_result, encode_extensions, failure, write_json_line};
use super::{
    CompletedMessage, ForwardWaiter, NEXT_REQ_ID, POOLED_LIFETIME_CPU_LIMIT_SECONDS, PinnedWorker,
    PooledWorker, Request, SessionOp, pool_sessions,
};
use crate::codemode::{ExecResult, ResolvedLimits};
use crate::host::Host;
use crate::tool_runtime::Prepared;

mod run_loop;

use run_loop::RunLoop;

// reason: each parameter is an independent input; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute(
    code: &str,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    extensions: Arc<Vec<Arc<dyn crate::host::Extension>>>,
    bindings: Arc<Vec<(String, Json)>>,
    limits: ResolvedLimits,
    custom_globals: Vec<(String, Json)>,
    cancelled: Arc<AtomicBool>,
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    session_store: Arc<dyn crate::repl::SessionStore>,
) -> ExecResult {
    execute_op(
        code,
        prepared,
        host,
        extensions,
        bindings,
        limits,
        custom_globals,
        cancelled,
        pool,
        session_store,
        SessionOp {
            op: None,
            session_id: None,
            run_id: None,
            snapshot: None,
            names: None,
        },
    )
}

/// Runs one session op and returns the worker's raw ExecResult. Unlike
/// `execute`, session-op results are NOT pooled back when they carry a
/// suspended snapshot (the worker session must stay resident for resume);
/// the caller keeps the worker warm via the session handle's pool slot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_op_raw(
    code: &str,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    extensions: Arc<Vec<Arc<dyn crate::host::Extension>>>,
    bindings: Arc<Vec<(String, Json)>>,
    limits: ResolvedLimits,
    custom_globals: Vec<(String, Json)>,
    cancelled: Arc<AtomicBool>,
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    session_store: Arc<dyn crate::repl::SessionStore>,
    sop: SessionOp,
) -> ExecResult {
    execute_op_inner(
        code,
        prepared,
        host,
        extensions,
        bindings,
        limits,
        custom_globals,
        cancelled,
        pool,
        session_store,
        sop,
    )
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_op(
    code: &str,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    extensions: Arc<Vec<Arc<dyn crate::host::Extension>>>,
    bindings: Arc<Vec<(String, Json)>>,
    limits: ResolvedLimits,
    custom_globals: Vec<(String, Json)>,
    cancelled: Arc<AtomicBool>,
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    session_store: Arc<dyn crate::repl::SessionStore>,
    sop: SessionOp,
) -> ExecResult {
    execute_op_inner(
        code,
        prepared,
        host,
        extensions,
        bindings,
        limits,
        custom_globals,
        cancelled,
        pool,
        session_store,
        sop,
    )
}

// reason: each parameter is an independent input; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_op_inner(
    code: &str,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    extensions: Arc<Vec<Arc<dyn crate::host::Extension>>>,
    bindings: Arc<Vec<(String, Json)>>,
    limits: ResolvedLimits,
    custom_globals: Vec<(String, Json)>,
    cancelled: Arc<AtomicBool>,
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    session_store: Arc<dyn crate::repl::SessionStore>,
    sop: SessionOp,
) -> ExecResult {
    if let Some(result) = await_checked_out_suspend(&sop) {
        return result;
    }
    if cancelled.load(Ordering::SeqCst) {
        return failure("Execution was cancelled before Bun Code Mode started.");
    }
    let (worker_path, bun) = match locate_worker() {
        Ok(found) => found,
        Err(result) => return result,
    };

    let timeout = Duration::from_millis(limits.timeout_ms.unwrap_or(0));
    let deadline = limits
        .timeout_ms
        .map(|_| Instant::now() + timeout)
        .or_else(|| {
            (sop.op.is_some() && sop.session_id.is_some())
                .then(|| Instant::now() + Duration::from_secs(30))
        });
    let functions = Arc::new(Mutex::new(
        crate::bun_host_values::FunctionRegistry::default(),
    ));
    let extension_definitions = match encode_extensions(&extensions, &functions) {
        Ok(value) => value,
        Err(error) => return failure(&error),
    };
    let pinned = sop.op.is_some() && sop.session_id.is_some();
    let req_id = if pinned {
        Some(NEXT_REQ_ID.fetch_add(1, Ordering::SeqCst))
    } else {
        None
    };
    let request = Request {
        req_id,
        op: sop.op.as_deref(),
        session_id: sop.session_id.as_deref(),
        run_id: sop.run_id.as_deref(),
        code,
        timeout_ms: limits.timeout_ms,
        bindings: &bindings,
        custom_globals: &custom_globals,
        extensions: &extension_definitions,
        tools: prepared.entries(),
        max_tool_calls: limits.max_tool_calls,
        max_output_bytes: limits.max_output_bytes,
        snapshot_b64: sop.snapshot.as_ref().map(|b| b64_encode(b)),
        names: sop.names.clone(),
    };

    let reuse_enabled =
        std::env::var_os("OPENCODE_RS_CODEMODE_BUN_REUSE").is_none_or(|value| value != "0");
    let per_run_cpu_limit_seconds = worker_cpu_limit_seconds(limits);
    let session_key = sop.session_id.clone();

    // Cell demux: a sibling cell of the same session cannot take the checked-out worker, so
    // deposit its request with the in-flight loop, which forwards it to the same worker —
    // co-active cells share one psychoscript session instead of splitting across workers.
    if pinned
        && sop.op.as_deref() == Some("cell")
        && let Some(result) =
            await_checked_out_cell(&session_key, req_id.unwrap(), &request, limits.timeout_ms)
    {
        return result;
    }

    // Pinned acquire (leaf-1.2.4): session ops always demux to the ONE worker
    // pinned for this session_id; one-shot ops keep the pooled fast path.
    let pinned_taken = if pinned {
        take_pinned_worker(&session_key)
    } else {
        None
    };
    let acquire = Acquire {
        pinned,
        reuse_enabled,
        pool,
        worker_path: &worker_path,
        bun: &bun,
        per_run_cpu_limit_seconds,
    };
    let mut worker = match acquire.worker(pinned_taken) {
        Ok(worker) => worker,
        Err(result) => return result,
    };
    let pid = worker.child.id();
    let start_cpu_ns = worker_rusage(pid).map(|(_, cpu_ns)| cpu_ns).unwrap_or(0);
    let per_run_cpu_limit_ns = per_run_cpu_limit_seconds.saturating_mul(1_000_000_000);

    let send_ok = {
        let Some(stdin) = worker.stdin.as_mut() else {
            worker.terminate();
            return failure("Bun Code Mode worker stdin was unavailable.");
        };
        write_json_line(stdin, &request).is_ok() && stdin.flush().is_ok()
    };
    if !send_ok {
        worker.terminate();
        return failure("Unable to send the program to the Bun Code Mode worker.");
    }

    // Register the checkout before the loop runs: a suspend deposited while this
    // (possibly first-ever) cell is in flight demuxes only when a pin entry
    // exists with no resident worker (`await_checked_out_suspend`). Without
    // this marker the first cell has no entry at all and a suspend would spawn
    // a fresh worker that owns no live program.
    if pinned && let Some(skey) = &session_key {
        pool_sessions()
            .lock()
            .entry(skey.clone())
            .or_insert_with(|| PinnedWorker {
                inner: None,
                suspend_waiters: std::collections::HashMap::new(),
                forward_waiters: Vec::new(),
            });
    }
    let (completed_tx, completed_rx) = mpsc::channel::<CompletedMessage>();
    RunLoop {
        worker,
        tasks: Vec::new(),
        handle: Handle::current(),
        completed_tx,
        completed_rx,
        pending_results: std::collections::HashMap::new(),
        suspend_forwarded: std::collections::HashMap::new(),
        own_result: None,
        pid,
        start_cpu_ns,
        per_run_cpu_limit_seconds,
        per_run_cpu_limit_ns,
        deadline,
        limits,
        pinned,
        forget: sop.op.as_deref() == Some("forget"),
        req_id,
        session_key,
        reuse_enabled,
        pool,
        prepared,
        host,
        cancelled,
        functions,
        session_store,
    }
    .run()
}

/// Cell demux: a cell op for a session whose pinned worker is checked out by a sibling cell
/// deposits its serialized request; the in-flight loop forwards it to the same worker and
/// routes the result back by request id (extension ids are deterministic per session, and
/// tool RPCs are answered by the in-flight loop's host — the same session host).
fn await_checked_out_cell(
    session_key: &Option<String>,
    req_id: u64,
    request: &Request,
    timeout_ms: Option<u64>,
) -> Option<ExecResult> {
    let skey = session_key.as_ref()?;
    let checked_out = {
        let sessions = pool_sessions().lock();
        sessions.get(skey).is_some_and(|pin| pin.inner.is_none())
    };
    if !checked_out {
        return None;
    }
    let line = serde_json::to_value(request).ok()?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<Json, String>>();
    {
        let mut sessions = pool_sessions().lock();
        sessions
            .entry(skey.clone())
            .or_insert_with(|| PinnedWorker {
                inner: None,
                suspend_waiters: std::collections::HashMap::new(),
                forward_waiters: Vec::new(),
            })
            .forward_waiters
            .push(ForwardWaiter {
                req_id,
                line,
                reply: tx,
            });
    }
    let wait =
        Duration::from_millis(timeout_ms.unwrap_or(30_000)).saturating_add(Duration::from_secs(30));
    Some(match rx.recv_timeout(wait) {
        Ok(Ok(value)) => decode_result(value),
        Ok(Err(e)) => failure(&e),
        Err(_) => failure("Bun cell timed out waiting for the in-flight session worker."),
    })
}

/// Suspend demux (leaf-1.2.4): a suspend for a session whose cell is in flight on its pinned worker cannot take
/// the worker (it's checked out). Deposit a waiter; the cell op's loop forwards + answers it.
fn await_checked_out_suspend(sop: &SessionOp) -> Option<ExecResult> {
    if sop.op.as_deref() == Some("suspend")
        && let Some(skey) = &sop.session_id
    {
        let checked_out = {
            let sessions = pool_sessions().lock();
            sessions.get(skey).is_some_and(|pin| pin.inner.is_none())
        };
        if checked_out {
            let run = sop.run_id.clone().unwrap_or_default();
            let (tx, rx) = std::sync::mpsc::channel::<Result<Json, String>>();
            {
                let mut sessions = pool_sessions().lock();
                sessions
                    .entry(skey.clone())
                    .or_insert_with(|| PinnedWorker {
                        inner: None,
                        suspend_waiters: std::collections::HashMap::new(),
                        forward_waiters: Vec::new(),
                    })
                    .suspend_waiters
                    .insert(run, tx);
            }
            return Some(match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(value)) => decode_result(value),
                Ok(Err(e)) => failure(&e),
                Err(_) => failure("Bun suspend timed out waiting for the in-flight cell."),
            });
        }
    }
    None
}

/// The worker script (`OPENCODE_RS_CODEMODE_BUN_WORKER`, next to the executable, or the in-tree `worker.ts`) and the
/// `bun` binary to run it with.
// reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
#[allow(clippy::result_large_err)]
fn locate_worker() -> Result<(PathBuf, OsString), ExecResult> {
    let worker_path = std::env::var_os("OPENCODE_RS_CODEMODE_BUN_WORKER")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|executable| executable.parent().map(Path::to_path_buf))
                .map(|parent| {
                    parent.join(format!(
                        "opencode-rs-codemode-bun-worker{}",
                        std::env::consts::EXE_SUFFIX
                    ))
                })
                .filter(|path| path.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bun-worker/worker.ts"));
    if !worker_path.is_file() {
        return Err(failure(
            "Bun Code Mode worker file was not found; set OPENCODE_RS_CODEMODE_BUN_WORKER.",
        ));
    }
    Ok((worker_path, resolve_bun()))
}

/// The Bun executable used for an in-tree worker script. An explicit
/// `OPENCODE_RS_CODEMODE_BUN` wins, then the Homebrew location (macOS), then the first
/// `bun` on `PATH`. Resolving to an absolute path matters under the Linux
/// bubblewrap sandbox: the worker runs with a fixed child `PATH`, so a bare
/// `bun` would not be found by `execvp` even when it is on the caller's path.
fn resolve_bun() -> OsString {
    if let Some(explicit) = std::env::var_os("OPENCODE_RS_CODEMODE_BUN") {
        return explicit;
    }
    let homebrew = Path::new("/opt/homebrew/bin/bun");
    if homebrew.is_file() {
        return homebrew.as_os_str().to_owned();
    }
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("bun"))
                .find(|candidate| candidate.is_file())
        })
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|| "bun".into())
}

/// Takes the live worker pinned for `session_key`; a dead pin is terminated and removed.
/// Checked-out pins (a sibling cell in flight) yield nothing here: suspend and cell ops
/// demux onto the checked-out worker instead (see `await_checked_out_*`).
fn take_pinned_worker(session_key: &Option<String>) -> Option<PooledWorker> {
    let mut pinned_taken: Option<PooledWorker> = None;
    if let Some(skey) = session_key {
        let mut sessions = pool_sessions().lock();
        let alive = sessions
            .get(skey)
            .map(|pin| pin.is_alive())
            .unwrap_or(false);
        if alive {
            if let Some(pin) = sessions.get_mut(skey) {
                pinned_taken = pin.take();
            }
        } else if sessions.contains_key(skey)
            && sessions.get(skey).is_some_and(|pin| pin.inner.is_some())
        {
            if let Some(pin) = sessions.get_mut(skey) {
                pin.terminate();
            }
            sessions.remove(skey);
        }
    }
    pinned_taken
}

/// How to get a worker when no pinned one was taken.
struct Acquire<'a> {
    pinned: bool,
    reuse_enabled: bool,
    pool: &'a Arc<Mutex<Option<PooledWorker>>>,
    worker_path: &'a Path,
    bun: &'a OsString,
    per_run_cpu_limit_seconds: u64,
}

impl Acquire<'_> {
    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn worker(&self, pinned_taken: Option<PooledWorker>) -> Result<PooledWorker, ExecResult> {
        let (pinned, reuse_enabled, per_run_cpu_limit_seconds) = (
            self.pinned,
            self.reuse_enabled,
            self.per_run_cpu_limit_seconds,
        );
        let worker_key = (self.worker_path.to_path_buf(), self.bun.clone());
        let mut worker = pinned_taken;
        if worker.is_none() && pinned {
            // Fresh spawn for a new pinned session (never the shared pool:
            // another session's worker must not receive this session's ops).
            let lifetime = per_run_cpu_limit_seconds.max(POOLED_LIFETIME_CPU_LIMIT_SECONDS);
            worker = match spawn_worker(self.worker_path, self.bun, worker_key.clone(), lifetime) {
                Ok(spawned) => Some(spawned),
                Err(message) => return Err(failure(&message)),
            };
        }
        if worker.is_none() && !pinned && reuse_enabled {
            worker = take_reusable_worker(self.pool, &worker_key, per_run_cpu_limit_seconds);
        }

        if worker.is_none() && !pinned {
            let lifetime_cpu_limit_seconds = if reuse_enabled {
                per_run_cpu_limit_seconds.max(POOLED_LIFETIME_CPU_LIMIT_SECONDS)
            } else {
                per_run_cpu_limit_seconds
            };
            worker = match spawn_worker(
                self.worker_path,
                self.bun,
                worker_key,
                lifetime_cpu_limit_seconds,
            ) {
                Ok(spawned) => Some(spawned),
                Err(message) => return Err(failure(&message)),
            };
        }

        Ok(worker.expect("worker spawned"))
    }
}
