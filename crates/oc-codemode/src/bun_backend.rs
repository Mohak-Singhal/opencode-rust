use serde::Serialize;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use tokio::runtime::Handle;

use crate::codemode::{ExecResult, ResolvedLimits, ToolCall};
use crate::host::{Extension, Host};
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::tool_runtime::{Prepared, ToolEntry};
use crate::worker_rpc::{execute_extension_getter, execute_extension_rpc, execute_tool_rpc};

static NEXT_REQ_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn pool_sessions() -> &'static SessionPool {
    static POOL: OnceLock<SessionPool> = OnceLock::new();
    POOL.get_or_init(|| Arc::new(Mutex::new(std::collections::HashMap::new())))
}

/// Pinned REPL-session workers (leaf-1.2.4): one Bun process per session_id,
/// held resident so session ops demux to the worker that owns the psychoscript
/// session. Released on forget / death / op failure. Keyed by session_id.
pub(crate) type SessionPool = Arc<Mutex<std::collections::HashMap<String, PinnedWorker>>>;

pub(crate) struct PinnedWorker {
    inner: Option<PooledWorker>,
    /// Suspend requests deposited for the in-flight cell's loop to consume
    /// (leaf-1.2.4 demux): run_id -> reply channel. The cell op's loop, running
    /// on the pinned worker, forwards the request line to the worker and
    /// routes its result back here.
    suspend_waiters:
        std::collections::HashMap<String, std::sync::mpsc::Sender<Result<Json, String>>>,
}

impl PinnedWorker {
    fn take(&mut self) -> Option<PooledWorker> {
        self.inner.take()
    }
    fn put(&mut self, worker: PooledWorker) {
        self.inner = Some(worker);
    }
    fn is_alive(&self) -> bool {
        match &self.inner {
            // kill(pid, 0): exists (zombies included; reaped lazily on take).
            Some(w) => unsafe { libc::kill(w.child.id() as libc::pid_t, 0) == 0 },
            None => false,
        }
    }
    fn terminate(&mut self) {
        if let Some(w) = self.inner.take() {
            w.terminate();
        }
    }
}

const DEFAULT_WORKER_CPU_LIMIT_SECONDS: u64 = 30;
const POOLED_LIFETIME_CPU_LIMIT_SECONDS: u64 = 120;
const MAX_POOLED_RUNS: u64 = 128;
const MAX_POOLED_IDLE_FOOTPRINT_BYTES: u64 = 128 * 1024 * 1024;
/// Enforced per-worker physical memory footprint ceiling (`ri_phys_footprint` via `proc_pid_rusage`).
pub(crate) const DEFAULT_WORKER_MEMORY_LIMIT_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Serialize)]
struct ExtensionDefinition {
    name: String,
    globals: Vec<(String, Json)>,
    modules: Vec<(String, String)>,
}

#[derive(serde::Serialize)]
struct Request<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    req_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    op: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<&'a str>,
    code: &'a str,
    timeout_ms: Option<u64>,
    bindings: &'a [(String, Json)],
    custom_globals: &'a [(String, Json)],
    extensions: &'a [ExtensionDefinition],
    tools: Vec<ToolEntry>,
    max_tool_calls: Option<usize>,
    max_output_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    names: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WorkerMessage {
    Rpc {
        id: u64,
        method: String,
        payload: Json,
    },
    Result {
        result: Json,
        #[serde(default, rename = "req_id")]
        req_id: Option<u64>,
    },
}

#[derive(serde::Serialize)]
struct WorkerResponse {
    #[serde(rename = "type")]
    message_type: &'static str,
    id: u64,
    result: Json,
}

#[derive(serde::Serialize)]
struct ExtensionSettled {
    #[serde(rename = "type")]
    message_type: &'static str,
    call_id: u64,
    result: Json,
}

enum CompletedMessage {
    Rpc { id: u64, result: Json },
    ExtensionSettled { call_id: u64, result: Json },
}

struct WorkerChild(std::process::Child);

impl std::ops::Deref for WorkerChild {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for WorkerChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for WorkerChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(crate) struct PooledWorker {
    worker_key: (PathBuf, OsString),
    child: WorkerChild,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Result<String, std::io::Error>>,
    reader_thread: Option<thread::JoinHandle<()>>,
    runs_completed: u64,
    lifetime_cpu_limit_seconds: u64,
}

impl PooledWorker {
    fn terminate(mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }

    fn finish_and_exit(mut self) -> bool {
        drop(self.stdin.take());
        // Bounded wait: if the worker does not exit promptly after stdin
        // closes (e.g. parked on a sync RPC), kill it rather than hang.
        let pid = self.child.id();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(handle) = self.reader_thread.take() {
                        let _ = handle.join();
                    }
                    return status.success();
                }
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        if let Some(handle) = self.reader_thread.take() {
                            let _ = handle.join();
                        }
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                    let _ = pid;
                }
                Err(_) => return false,
            }
        }
    }
}

impl Drop for PooledWorker {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

/// One Bun-worker operation (leaf-1.2.3 session protocol).
#[derive(Clone)]
pub(crate) struct SessionOp {
    pub op: Option<String>,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub snapshot: Option<Vec<u8>>,
    pub names: Option<Vec<String>>,
}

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

fn spawn_worker(
    worker: &Path,
    bun: &OsString,
    worker_key: (PathBuf, OsString),
    lifetime_cpu_limit_seconds: u64,
) -> Result<PooledWorker, String> {
    let worker_dir = worker.parent().unwrap_or_else(|| Path::new("."));
    let sandbox = "/usr/bin/sandbox-exec";
    if !Path::new(sandbox).is_file() {
        return Err("macOS sandbox-exec is required for the Bun Code Mode worker.".into());
    }
    let compiled_worker = worker.extension().is_none();
    let executable = if compiled_worker {
        worker.as_os_str()
    } else {
        bun.as_os_str()
    };
    let policy = sandbox_policy(Path::new(executable));
    let mut command = Command::new(sandbox);
    command.args(["-p", &policy]).arg("--").arg(executable);
    if !compiled_worker {
        command.arg(worker);
    }
    command
        .current_dir(worker_dir)
        .env_clear()
        .env("TZ", "UTC")
        .env("PATH", "/opt/homebrew/bin:/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_worker_cpu_limit(&mut command, lifetime_cpu_limit_seconds);
    let mut child = WorkerChild(
        command
            .spawn()
            .map_err(|error| format!("Unable to start the Bun Code Mode worker: {error}"))?,
    );
    let Some(stdin) = child.stdin.take() else {
        return Err("Bun Code Mode worker stdin was unavailable.".into());
    };
    let Some(stdout) = child.stdout.take() else {
        return Err("Bun Code Mode worker stdout was unavailable.".into());
    };
    let (tx, rx) = mpsc::sync_channel(8);
    let reader_thread = thread::Builder::new()
        .name("codemode-bun-worker-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.by_ref().take(8 * 1024 * 1024).read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        })
        .map_err(|_| "Unable to start the Bun Code Mode worker reader.".to_string())?;
    Ok(PooledWorker {
        worker_key,
        child,
        stdin: Some(stdin),
        rx,
        reader_thread: Some(reader_thread),
        runs_completed: 0,
        lifetime_cpu_limit_seconds,
    })
}

fn take_reusable_worker(
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    worker_key: &(PathBuf, OsString),
    needed_cpu_seconds: u64,
) -> Option<PooledWorker> {
    let mut candidate = pool.lock().ok().and_then(|mut slot| slot.take())?;
    if &candidate.worker_key != worker_key {
        return None;
    }
    if !can_keep_worker(&mut candidate, needed_cpu_seconds) {
        return None;
    }
    if !matches!(candidate.rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return None;
    }
    Some(candidate)
}

fn can_keep_worker(worker: &mut PooledWorker, needed_cpu_seconds: u64) -> bool {
    if worker.runs_completed >= MAX_POOLED_RUNS {
        return false;
    }
    if !matches!(worker.child.try_wait(), Ok(None)) {
        return false;
    }
    let Some((phys_footprint, cpu_ns)) = worker_rusage(worker.child.id()) else {
        return false;
    };
    if phys_footprint > MAX_POOLED_IDLE_FOOTPRINT_BYTES {
        return false;
    }
    let lifetime_ns = worker
        .lifetime_cpu_limit_seconds
        .saturating_mul(1_000_000_000);
    let needed_ns = needed_cpu_seconds.saturating_mul(1_000_000_000);
    lifetime_ns.saturating_sub(cpu_ns) > needed_ns
}

/// Builds the macOS Seatbelt profile for the worker. PsychoScript confines user code to the
/// interpreter API (no Node fs/process/net globals); OS policy denies writes, network, forks,
/// and execve outside the canonical worker binary. Reads remain allowed so dyld and Bun can load.
fn sandbox_policy(executable: &Path) -> String {
    let resolved = std::fs::canonicalize(executable).ok();
    if let Some(path) = resolved
        && let Some(text) = path.to_str()
        && !text.contains('"')
        && !text.contains('\\')
    {
        format!(
            "(version 1) (allow default) (deny file-write*) (deny network*) (deny process-fork) (deny process-exec*) (allow process-exec (literal \"{text}\"))"
        )
    } else {
        "(version 1) (allow default) (deny file-write*) (deny network*) (deny process-fork)".into()
    }
}

#[allow(deprecated)]
fn mach_ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    let &(numer, denom) = TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
        unsafe {
            libc::mach_timebase_info(&mut info);
        }
        (u64::from(info.numer.max(1)), u64::from(info.denom.max(1)))
    });
    ((u128::from(ticks) * u128::from(numer)) / u128::from(denom)) as u64
}

fn worker_rusage(pid: u32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    if rc != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let cpu_ticks = info.ri_user_time.saturating_add(info.ri_system_time);
    Some((info.ri_phys_footprint, mach_ticks_to_ns(cpu_ticks)))
}

fn decode_result(value: Json) -> ExecResult {
    let logs = value.get("logs").and_then(Json::as_array).map(|items| {
        items
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect()
    });
    let truncated = value
        .get("truncated")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let tool_calls: Vec<ToolCall> = value
        .get("toolCalls")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    if value.get("ok") == Some(&Json::Bool(true)) {
        // Session-op payloads (leaf-1.2.3) carry bindings/snapshot at top level:
        // preserve the whole object as the value so handles can read them.
        let session_payload = value.get("bindings").is_some()
            || value.get("snapshot").is_some()
            || value.get("unloaded").is_some()
            || value.get("runs").is_some();
        ExecResult::Success {
            value: if session_payload {
                value.clone()
            } else {
                value.get("value").cloned().unwrap_or(Json::Null)
            },
            warnings: value
                .get("warnings")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok()),
            logs,
            truncated,
            tool_calls,
        }
    } else {
        let error = value
            .get("error")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_else(|| {
                Diagnostic::new(
                    DiagnosticKind::ExecutionFailure,
                    "Bun Code Mode returned an invalid failure.",
                )
            });
        ExecResult::Failure {
            error,
            logs,
            truncated,
            tool_calls,
        }
    }
}

fn encode_extensions(
    extensions: &[Arc<dyn Extension>],
    functions: &Arc<std::sync::Mutex<crate::bun_host_values::FunctionRegistry>>,
) -> Result<Vec<ExtensionDefinition>, String> {
    let mut definitions = Vec::with_capacity(extensions.len());
    for extension in extensions {
        let mut registry = functions
            .lock()
            .map_err(|_| "Bun Code Mode extension registry was poisoned.".to_string())?;
        let globals = extension
            .values()
            .into_iter()
            .map(|(name, value)| {
                let crate::bun_host_values::FunctionRegistry {
                    functions: registered,
                    getters,
                    next_id,
                } = &mut *registry;
                let value = crate::bun_host_values::encode(&value, registered, getters, next_id);
                (name, value)
            })
            .collect();
        definitions.push(ExtensionDefinition {
            name: extension.name().to_string(),
            globals,
            modules: extension.modules(),
        });
    }
    Ok(definitions)
}

fn b64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn write_json_line(writer: &mut impl Write, value: &impl Serialize) -> std::io::Result<()> {
    let encoded = serde_json::to_string(value).map_err(std::io::Error::other)?;
    let encoded = encoded
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")
}

fn failure(message: &str) -> ExecResult {
    ExecResult::Failure {
        error: Diagnostic::new(DiagnosticKind::ExecutionFailure, message),
        logs: None,
        truncated: false,
        tool_calls: Vec::new(),
    }
}

fn worker_cpu_limit_seconds(limits: ResolvedLimits) -> u64 {
    limits
        .timeout_ms
        .map(|ms| ms.div_ceil(1_000).saturating_add(2))
        .unwrap_or(DEFAULT_WORKER_CPU_LIMIT_SECONDS)
}

fn configure_worker_cpu_limit(command: &mut Command, seconds: u64) {
    use std::os::unix::process::CommandExt;
    let soft = seconds.min(libc::rlim_t::MAX as u64) as libc::rlim_t;
    let hard = soft.saturating_add(1);
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: soft,
                rlim_max: hard,
            };
            if libc::setrlimit(libc::RLIMIT_CPU, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
}
