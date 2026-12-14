//! Execution entry points: one-shot runs, REPL session operations, and the request loop that serves a worker's tool,
//! extension, and suspend messages until it returns a result.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use tokio::runtime::Handle;

use super::process::{
    can_keep_worker, spawn_worker, take_reusable_worker, worker_cpu_limit_seconds, worker_rusage,
};
use super::wire::{b64_encode, decode_result, encode_extensions, failure, write_json_line};
use super::{
    CompletedMessage, DEFAULT_WORKER_CPU_LIMIT_SECONDS, DEFAULT_WORKER_MEMORY_LIMIT_BYTES,
    ExtensionSettled, NEXT_REQ_ID, POOLED_LIFETIME_CPU_LIMIT_SECONDS, PinnedWorker, PooledWorker,
    Request, SessionOp, WorkerMessage, WorkerResponse, pool_sessions,
};
use crate::codemode::{ExecResult, ResolvedLimits};
use crate::host::Host;
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::tool_runtime::Prepared;
use crate::worker_rpc::{execute_extension_getter, execute_extension_rpc, execute_tool_rpc};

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

#[allow(clippy::too_many_arguments)]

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
    // Suspend demux (leaf-1.2.4): a suspend for a session whose cell is
    // in flight on its pinned worker cannot take the worker (it's checked
    // out). Deposit a waiter; the cell op's loop forwards + answers it.
    if sop.op.as_deref() == Some("suspend") {
        if let Some(skey) = &sop.session_id {
            let checked_out = {
                let sessions = pool_sessions().lock().unwrap();
                sessions.get(skey).is_some_and(|pin| pin.inner.is_none())
            };
            if checked_out {
                let run = sop.run_id.clone().unwrap_or_default();
                let (tx, rx) = std::sync::mpsc::channel::<Result<Json, String>>();
                {
                    let mut sessions = pool_sessions().lock().unwrap();
                    sessions
                        .entry(skey.clone())
                        .or_insert_with(|| PinnedWorker {
                            inner: None,
                            suspend_waiters: std::collections::HashMap::new(),
                        })
                        .suspend_waiters
                        .insert(run, tx);
                }
                return match rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(Ok(value)) => decode_result(value),
                    Ok(Err(e)) => failure(&e),
                    Err(_) => failure("Bun suspend timed out waiting for the in-flight cell."),
                };
            }
        }
    }
    if cancelled.load(Ordering::SeqCst) {
        return failure("Execution was cancelled before Bun Code Mode started.");
    }

    let worker_path = std::env::var_os("OPENCODE_RS_CODEMODE_BUN_WORKER")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|executable| executable.parent().map(Path::to_path_buf))
                .map(|parent| parent.join("opencode-rs-codemode-bun-worker"))
                .filter(|path| path.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bun-worker/worker.ts"));
    if !worker_path.is_file() {
        return failure("Bun Code Mode worker file was not found; set OPENCODE_RS_CODEMODE_BUN_WORKER.");
    }
    let bun = std::env::var_os("OPENCODE_RS_CODEMODE_BUN").unwrap_or_else(|| {
        let homebrew = Path::new("/opt/homebrew/bin/bun");
        if homebrew.is_file() {
            homebrew.as_os_str().to_owned()
        } else {
            "bun".into()
        }
    });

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

    let reuse_enabled = std::env::var_os("OPENCODE_RS_CODEMODE_BUN_REUSE").is_none_or(|value| value != "0");
    let per_run_cpu_limit_seconds = worker_cpu_limit_seconds(limits);
    let worker_key = (worker_path.clone(), bun.clone());
    let session_key = sop.session_id.clone();

    // Pinned acquire (leaf-1.2.4): session ops always demux to the ONE worker
    // pinned for this session_id; one-shot ops keep the pooled fast path.
    let mut pinned_taken: Option<PooledWorker> = None;
    if pinned {
        if let Some(skey) = &session_key {
            let mut sessions = pool_sessions().lock().unwrap();
            let alive = sessions
                .get(skey)
                .map(|pin| pin.is_alive())
                .unwrap_or(false);
            if alive {
                if let Some(pin) = sessions.get_mut(skey) {
                    pinned_taken = pin.take();
                }
            } else if sessions.contains_key(skey) {
                if let Some(pin) = sessions.get_mut(skey) {
                    pin.terminate();
                }
                sessions.remove(skey);
            }
        }
    }

    let mut worker = pinned_taken;
    if worker.is_none() && pinned {
        // Fresh spawn for a new pinned session (never the shared pool:
        // another session's worker must not receive this session's ops).
        let lifetime = per_run_cpu_limit_seconds.max(POOLED_LIFETIME_CPU_LIMIT_SECONDS);
        worker = match spawn_worker(&worker_path, &bun, worker_key.clone(), lifetime) {
            Ok(spawned) => Some(spawned),
            Err(message) => return failure(&message),
        };
    }
    if worker.is_none() && !pinned && reuse_enabled {
        worker = take_reusable_worker(pool, &worker_key, per_run_cpu_limit_seconds);
    }

    if worker.is_none() && !pinned {
        let lifetime_cpu_limit_seconds = if reuse_enabled {
            per_run_cpu_limit_seconds.max(POOLED_LIFETIME_CPU_LIMIT_SECONDS)
        } else {
            per_run_cpu_limit_seconds
        };
        worker = match spawn_worker(&worker_path, &bun, worker_key, lifetime_cpu_limit_seconds) {
            Ok(spawned) => Some(spawned),
            Err(message) => return failure(&message),
        };
    }

    let mut worker = worker.expect("worker spawned");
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

    let (completed_tx, completed_rx) = mpsc::channel::<CompletedMessage>();
    let mut pending_results: std::collections::HashMap<u64, Vec<Json>> =
        std::collections::HashMap::new();
    let mut suspend_forwarded: std::collections::HashMap<
        u64,
        std::sync::mpsc::Sender<Result<Json, String>>,
    > = std::collections::HashMap::new();
    let mut own_result: Option<Json> = None;
    let mut tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let handle = Handle::current();
    loop {
        if cancelled.load(Ordering::SeqCst) {
            worker.terminate();
            for task in tasks.drain(..) {
                task.abort();
            }
            return failure("Execution was cancelled.");
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            worker.terminate();
            for task in tasks.drain(..) {
                task.abort();
            }
            return ExecResult::Failure {
                error: Diagnostic::new(
                    DiagnosticKind::TimeoutExceeded,
                    format!(
                        "Execution timed out after {}ms.",
                        limits.timeout_ms.unwrap_or(0)
                    ),
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            };
        }
        if let Some((phys_footprint, cpu_ns)) = worker_rusage(pid) {
            if phys_footprint > DEFAULT_WORKER_MEMORY_LIMIT_BYTES {
                worker.terminate();
                for task in tasks.drain(..) {
                    task.abort();
                }
                return failure(&format!(
                    "Bun Code Mode worker exceeded the {} MiB memory limit.",
                    DEFAULT_WORKER_MEMORY_LIMIT_BYTES / (1024 * 1024)
                ));
            }
            if cpu_ns.saturating_sub(start_cpu_ns) > per_run_cpu_limit_ns {
                worker.terminate();
                for task in tasks.drain(..) {
                    task.abort();
                }
                return failure(&format!(
                    "Bun Code Mode worker exceeded the {per_run_cpu_limit_seconds}s CPU time limit."
                ));
            }
        }
        // Forward deposited suspend requests to this (pinned) worker.
        if pinned {
            if let Some(skey) = &session_key {
                let waiters: Vec<(String, std::sync::mpsc::Sender<Result<Json, String>>)> = {
                    let mut sessions = pool_sessions().lock().unwrap();
                    match sessions.get_mut(skey) {
                        Some(pin) => pin.suspend_waiters.drain().collect::<Vec<_>>(),
                        None => Vec::new(),
                    }
                };
                for (run_id, sender) in waiters {
                    let sreq = NEXT_REQ_ID.fetch_add(1, Ordering::SeqCst);
                    let line = serde_json::json!({
                        "req_id": sreq,
                        "op": "suspend",
                        "session_id": skey,
                        "run_id": run_id,
                        "code": "",
                        "timeout_ms": limits.timeout_ms,
                        "bindings": [],
                        "custom_globals": [],
                        "extensions": [],
                        "tools": [],
                        "max_tool_calls": limits.max_tool_calls,
                        "max_output_bytes": limits.max_output_bytes,
                    });
                    let sent = match worker.stdin.as_mut() {
                        Some(stdin) => {
                            write_json_line(stdin, &line).is_ok() && stdin.flush().is_ok()
                        }
                        None => false,
                    };
                    if sent {
                        suspend_forwarded.insert(sreq, sender);
                    } else {
                        let _ = sender.send(Err("Bun suspend forward failed.".into()));
                    }
                }
            }
        }
        while let Ok(message) = completed_rx.try_recv() {
            let write_ok = {
                let Some(stdin) = worker.stdin.as_mut() else {
                    worker.terminate();
                    for task in tasks.drain(..) {
                        task.abort();
                    }
                    return failure("Bun Code Mode worker stdin was unavailable.");
                };
                let result = match message {
                    CompletedMessage::Rpc { id, result } => write_json_line(
                        stdin,
                        &WorkerResponse {
                            message_type: "response",
                            id,
                            result,
                        },
                    ),
                    CompletedMessage::ExtensionSettled { call_id, result } => write_json_line(
                        stdin,
                        &ExtensionSettled {
                            message_type: "extension_settled",
                            call_id,
                            result,
                        },
                    ),
                };
                result.is_ok() && stdin.flush().is_ok()
            };
            if !write_ok {
                worker.terminate();
                for task in tasks.drain(..) {
                    task.abort();
                }
                return failure("Unable to reply to a Bun Code Mode host call.");
            }
        }
        tasks.retain(|task| !task.is_finished());
        match worker.rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => {
                let message = match serde_json::from_str::<WorkerMessage>(&line) {
                    Ok(message) => message,
                    Err(error) => {
                        worker.terminate();
                        for task in tasks.drain(..) {
                            task.abort();
                        }
                        return failure(&format!(
                            "Bun Code Mode worker sent an invalid message: {error}"
                        ));
                    }
                };
                match message {
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } if method == "tool_execute" => {
                        let task_prepared = prepared.clone();
                        let task_host = host.clone();
                        let task_cancelled = cancelled.clone();
                        let task_tx = completed_tx.clone();
                        tasks.push(handle.spawn(async move {
                            let result = execute_tool_rpc(
                                payload,
                                task_prepared,
                                task_host,
                                task_cancelled,
                                deadline,
                            )
                            .await;
                            let _ = task_tx.send(CompletedMessage::Rpc { id, result });
                        }));
                    }
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } if method == "extension_execute" => {
                        let function_id = payload
                            .get("function_id")
                            .and_then(Json::as_u64)
                            .unwrap_or(0);
                        let function = functions
                            .lock()
                            .ok()
                            .and_then(|registry| registry.functions.get(&function_id).cloned());
                        let Some(function) = function else {
                            worker.terminate();
                            for task in tasks.drain(..) {
                                task.abort();
                            }
                            return failure(
                                "Bun Code Mode worker called an unknown extension global.",
                            );
                        };
                        let task_host = host.clone();
                        let task_cancelled = cancelled.clone();
                        let task_functions = functions.clone();
                        let task_tx = completed_tx.clone();
                        tasks.push(handle.spawn(async move {
                            let call_id =
                                payload.get("call_id").and_then(Json::as_u64).unwrap_or(0);
                            let result = execute_extension_rpc(
                                payload,
                                function,
                                task_host,
                                task_cancelled,
                                deadline,
                                task_functions,
                            )
                            .await;
                            let pending = result.pending;
                            let _ = task_tx.send(CompletedMessage::Rpc {
                                id,
                                result: result.immediate,
                            });
                            if let Some(pending) = pending {
                                let result = pending.await;
                                let _ = task_tx
                                    .send(CompletedMessage::ExtensionSettled { call_id, result });
                            }
                        }));
                    }
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } if method == "extension_getter" => {
                        let result = execute_extension_getter(payload, &functions);
                        let write_ok = {
                            let Some(stdin) = worker.stdin.as_mut() else {
                                worker.terminate();
                                for task in tasks.drain(..) {
                                    task.abort();
                                }
                                return failure("Bun Code Mode worker stdin was unavailable.");
                            };
                            write_json_line(
                                stdin,
                                &WorkerResponse {
                                    message_type: "response",
                                    id,
                                    result,
                                },
                            )
                            .is_ok()
                                && stdin.flush().is_ok()
                        };
                        if !write_ok {
                            worker.terminate();
                            for task in tasks.drain(..) {
                                task.abort();
                            }
                            return failure("Unable to reply to a Bun Code Mode extension getter.");
                        }
                    }
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } if method == "store_get" || method == "store_put_batch" => {
                        let result = crate::worker_rpc::execute_store_rpc(
                            &method,
                            &payload,
                            session_store.as_ref(),
                        );
                        let write_ok = {
                            let Some(stdin) = worker.stdin.as_mut() else {
                                worker.terminate();
                                for task in tasks.drain(..) {
                                    task.abort();
                                }
                                return failure("Bun Code Mode worker stdin was unavailable.");
                            };
                            write_json_line(
                                stdin,
                                &WorkerResponse {
                                    message_type: "response",
                                    id,
                                    result,
                                },
                            )
                            .is_ok()
                                && stdin.flush().is_ok()
                        };
                        if !write_ok {
                            worker.terminate();
                            for task in tasks.drain(..) {
                                task.abort();
                            }
                            return failure("Unable to reply to a Bun Code Mode store RPC.");
                        }
                    }
                    WorkerMessage::Rpc { method, .. } => {
                        worker.terminate();
                        for task in tasks.drain(..) {
                            task.abort();
                        }
                        return failure(&format!(
                            "Unknown Bun Code Mode worker RPC method '{method}'."
                        ));
                    }
                    WorkerMessage::Result {
                        result,
                        req_id: rid,
                    } => {
                        if let Some(got) = rid {
                            if let Some(sender) = suspend_forwarded.remove(&got) {
                                let _ = sender.send(Ok(result));
                                if suspend_forwarded.is_empty() {
                                    if let Some(own) = own_result.take() {
                                        for task in tasks.drain(..) {
                                            task.abort();
                                        }
                                        worker.runs_completed =
                                            worker.runs_completed.saturating_add(1);
                                        if let Some(skey) = &session_key {
                                            let mut sessions = pool_sessions().lock().unwrap();
                                            sessions
                                                .entry(skey.clone())
                                                .or_insert_with(|| PinnedWorker {
                                                    inner: None,
                                                    suspend_waiters: std::collections::HashMap::new(
                                                    ),
                                                })
                                                .put(worker);
                                        } else {
                                            worker.finish_and_exit();
                                        }
                                        return decode_result(own);
                                    }
                                }
                                continue;
                            }
                        }
                        if let (Some(want), Some(got)) = (req_id, rid) {
                            if want != got {
                                // Out-of-order session completion (a sibling cell
                                // finished first): buffer and keep waiting for ours.
                                let slot = pending_results.entry(got).or_insert_with(Vec::new);
                                slot.push(result);
                                continue;
                            }
                        }
                        if pinned && !suspend_forwarded.is_empty() {
                            // Own result arrived before a forwarded suspend's
                            // result: stash ours and keep routing until every
                            // forwarded suspend is answered (leaf-1.2.4 demux).
                            own_result = Some(result);
                            continue;
                        }
                        for task in tasks.drain(..) {
                            task.abort();
                        }
                        worker.runs_completed = worker.runs_completed.saturating_add(1);
                        if pinned {
                            // Retain the pin: the worker owns the psychoscript
                            // session across ops. `forget` releases it.
                            if sop.op.as_deref() == Some("forget") {
                                if let Some(skey) = &session_key {
                                    pool_sessions().lock().unwrap().remove(skey);
                                }
                                worker.terminate();
                            } else if let Some(skey) = &session_key {
                                let mut sessions = pool_sessions().lock().unwrap();
                                sessions
                                    .entry(skey.clone())
                                    .or_insert_with(|| PinnedWorker {
                                        inner: None,
                                        suspend_waiters: std::collections::HashMap::new(),
                                    })
                                    .put(worker);
                            } else {
                                worker.finish_and_exit();
                            }
                            return decode_result(result);
                        }
                        let can_pool = reuse_enabled
                            && can_keep_worker(&mut worker, DEFAULT_WORKER_CPU_LIMIT_SECONDS);
                        if can_pool
                            && let Ok(mut slot) = pool.lock()
                            && slot.is_none()
                        {
                            *slot = Some(worker);
                            return decode_result(result);
                        }
                        if !worker.finish_and_exit() {
                            return failure("Bun Code Mode worker exited unsuccessfully.");
                        }
                        return decode_result(result);
                    }
                }
            }
            Ok(Err(error)) => {
                worker.terminate();
                for task in tasks.drain(..) {
                    task.abort();
                }
                return failure(&format!(
                    "Unable to read the Bun Code Mode worker result: {error}"
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                worker.terminate();
                for task in tasks.drain(..) {
                    task.abort();
                }
                return failure("Bun Code Mode worker stopped without a result.");
            }
        }
    }
}
