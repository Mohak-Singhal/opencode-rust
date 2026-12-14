//! The isolated worker subprocess: spawning it under a CPU limit, and its stdio entry point.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rand::RngCore;
use serde_json::{Value as Json, json};
use tokio::runtime::Handle;

use super::in_process::execute;
use super::{
    MAX_CRYPTO_RANDOM_BYTES, WorkerChild, WorkerMessage, WorkerRequest, WorkerResponse, failure,
};
use crate::codemode::{ExecResult, ResolvedLimits};
use crate::host::Host;
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::tool_runtime::Prepared;
use crate::worker_rpc::execute_tool_rpc;

fn worker_executable() -> Result<std::path::PathBuf, String> {
    if let Some(path) = std::env::var_os("OPENCODE_RS_CODEMODE_JSC_WORKER") {
        let path = std::path::PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "JavaScriptCore worker does not exist at {}.",
            path.display()
        ));
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    executable
        .ancestors()
        .map(|directory| directory.join("opencode-rs-codemode-jsc-worker"))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            "JavaScriptCore worker executable was not found beside the application.".into()
        })
}

/// Kill the worker and reap it.
fn kill_worker(child: &mut WorkerChild) {
    let _ = child.kill();
    let _ = child.wait();
}

fn abort_host_tasks(host_tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
    for task in host_tasks.drain(..) {
        task.abort();
    }
}

/// Write one newline-terminated response to the worker; false when the pipe is broken.
fn send_response(stdin: &mut std::process::ChildStdin, id: u64, result: Json) -> bool {
    !(serde_json::to_writer(&mut *stdin, &WorkerResponse { id, result }).is_err()
        || stdin.write_all(b"\n").is_err()
        || stdin.flush().is_err())
}

/// The worker's pipes and the channel its reader thread feeds.
struct WorkerIo {
    child: WorkerChild,
    stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<std::io::Result<String>>,
}

/// Spawn the sandboxed worker, send it the program, and start the thread that reads its stdout.
fn start_worker(request: &WorkerRequest, limits: ResolvedLimits) -> Result<WorkerIo, ExecResult> {
    let path = match worker_executable() {
        Ok(path) => path,
        Err(error) => return Err(failure(&error, Vec::new())),
    };
    // JavaScriptCore runs without ambient environment, filesystem writes, or network access.
    // Host capabilities remain in the parent and cross this boundary only through RPC.
    let sandbox = "/usr/bin/sandbox-exec";
    if !std::path::Path::new(sandbox).is_file() {
        return Err(failure(
            "macOS sandbox-exec is required for JavaScriptCore worker isolation.",
            Vec::new(),
        ));
    }
    let mut command = Command::new(sandbox);
    command
        .args([
            "-p",
            "(version 1) (allow default) (deny file-write*) (deny network*)",
        ])
        .arg(path)
        .arg("--stdio")
        .env_clear()
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_worker_cpu_limit(&mut command, worker_cpu_limit_seconds(limits));
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Err(failure(
                &format!("Unable to start the JavaScriptCore worker: {error}"),
                Vec::new(),
            ));
        }
    };
    let mut child = WorkerChild(child);
    let Some(mut stdin) = child.stdin.take() else {
        kill_worker(&mut child);
        return Err(failure(
            "JavaScriptCore worker stdin was unavailable.",
            Vec::new(),
        ));
    };
    let Some(stdout) = child.stdout.take() else {
        kill_worker(&mut child);
        return Err(failure(
            "JavaScriptCore worker stdout was unavailable.",
            Vec::new(),
        ));
    };
    if let Err(error) = serde_json::to_writer(&mut stdin, request)
        .and_then(|_| stdin.write_all(b"\n").map_err(serde_json::Error::io))
    {
        kill_worker(&mut child);
        return Err(failure(
            &format!("Unable to send the program to the JavaScriptCore worker: {error}"),
            Vec::new(),
        ));
    }
    let (tx, rx) = mpsc::sync_channel(8);
    let reader = thread::Builder::new()
        .name("codemode-jsc-worker-reader".into())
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
        });
    if reader.is_err() {
        kill_worker(&mut child);
        return Err(failure(
            "Unable to start the JavaScriptCore worker reader.",
            Vec::new(),
        ));
    }
    Ok(WorkerIo { child, stdin, rx })
}

/// The reply to the worker's `crypto_random` RPC.
fn crypto_random_result(payload: &Json) -> Json {
    let length = payload
        .get("length")
        .and_then(Json::as_u64)
        .and_then(|length| usize::try_from(length).ok())
        .filter(|length| *length <= MAX_CRYPTO_RANDOM_BYTES);
    if let Some(length) = length {
        let mut bytes = vec![0; length];
        rand::rng().fill_bytes(&mut bytes);
        json!({"ok":true,"has_value":true,"value":bytes})
    } else {
        json!({"ok":false,"error":"Invalid crypto random byte request."})
    }
}

/// Logs the worker streams back, capped by `max_output_bytes`.
#[derive(Default)]
struct WorkerLogs {
    lines: Vec<String>,
    bytes: usize,
    truncated: bool,
}

impl WorkerLogs {
    fn push(&mut self, line: String, max_output_bytes: Option<usize>) {
        let bytes = line.len().saturating_add(1);
        if max_output_bytes.is_none_or(|max| self.bytes.saturating_add(bytes) <= max) {
            self.bytes = self.bytes.saturating_add(bytes);
            self.lines.push(line);
        } else {
            self.truncated = true;
        }
    }
}

pub(super) fn execute_isolated(
    code: &str,
    prepared: &Arc<Prepared>,
    host: &Arc<dyn Host>,
    bindings: &[(String, Json)],
    custom_globals: &[(String, Json)],
    limits: ResolvedLimits,
    cancelled: Arc<AtomicBool>,
) -> ExecResult {
    let timeout = Duration::from_millis(limits.timeout_ms.unwrap_or(0));
    let deadline = limits.timeout_ms.map(|_| Instant::now() + timeout);
    let request = WorkerRequest {
        code: code.to_string(),
        bindings: bindings.to_vec(),
        custom_globals: custom_globals.to_vec(),
        tools: prepared.entries(),
        max_tool_calls: limits.max_tool_calls,
        max_output_bytes: limits.max_output_bytes,
    };
    let WorkerIo {
        mut child,
        mut stdin,
        rx,
    } = match start_worker(&request, limits) {
        Ok(io) => io,
        Err(result) => return result,
    };

    let (completed_tx, completed_rx) = mpsc::channel();
    let mut host_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let handle = Handle::current();
    let mut logs = WorkerLogs::default();

    loop {
        if cancelled.load(Ordering::SeqCst) {
            kill_worker(&mut child);
            abort_host_tasks(&mut host_tasks);
            return failure("Execution was cancelled.", Vec::new());
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            kill_worker(&mut child);
            abort_host_tasks(&mut host_tasks);
            return ExecResult::Failure {
                error: Diagnostic::new(
                    DiagnosticKind::TimeoutExceeded,
                    format!(
                        "Execution timed out after {}ms.",
                        limits.timeout_ms.unwrap_or(0)
                    ),
                ),
                logs: (!logs.lines.is_empty()).then(|| logs.lines.clone()),
                truncated: logs.truncated,
                tool_calls: Vec::new(),
            };
        }
        while let Ok((id, result)) = completed_rx.try_recv() {
            if !send_response(&mut stdin, id, result) {
                kill_worker(&mut child);
                abort_host_tasks(&mut host_tasks);
                return failure("Unable to reply to the JavaScriptCore worker.", Vec::new());
            }
        }
        host_tasks.retain(|task| !task.is_finished());
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => {
                let message = match serde_json::from_str::<WorkerMessage>(&line) {
                    Ok(message) => message,
                    Err(error) => {
                        kill_worker(&mut child);
                        return failure(
                            &format!("JavaScriptCore worker sent an invalid message: {error}"),
                            Vec::new(),
                        );
                    }
                };
                match message {
                    WorkerMessage::Log { line } => logs.push(line, limits.max_output_bytes),
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } => {
                        if method == "crypto_random" {
                            let result = crypto_random_result(&payload);
                            if !send_response(&mut stdin, id, result) {
                                kill_worker(&mut child);
                                return failure(
                                    "Unable to reply to the JavaScriptCore worker.",
                                    Vec::new(),
                                );
                            }
                        } else if method == "tool_execute" {
                            let task_host = host.clone();
                            let task_prepared = prepared.clone();
                            let task_cancelled = cancelled.clone();
                            let task_tx = completed_tx.clone();
                            host_tasks.push(handle.spawn(async move {
                                let result = execute_tool_rpc(
                                    payload,
                                    task_prepared,
                                    task_host,
                                    task_cancelled,
                                    deadline,
                                )
                                .await;
                                let _ = task_tx.send((id, result));
                            }));
                        } else {
                            kill_worker(&mut child);
                            return failure(
                                &format!("Unknown JavaScriptCore worker RPC method '{method}'."),
                                Vec::new(),
                            );
                        }
                    }
                    WorkerMessage::Result { result } => {
                        abort_host_tasks(&mut host_tasks);
                        let status = child.wait();
                        if !matches!(status, Ok(status) if status.success()) {
                            return failure(
                                "JavaScriptCore worker exited unsuccessfully.",
                                Vec::new(),
                            );
                        }
                        return result;
                    }
                }
            }
            Ok(Err(error)) => {
                kill_worker(&mut child);
                abort_host_tasks(&mut host_tasks);
                return failure(
                    &format!("Unable to read the JavaScriptCore worker result: {error}"),
                    Vec::new(),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                kill_worker(&mut child);
                abort_host_tasks(&mut host_tasks);
                return failure(
                    "JavaScriptCore worker stopped without a result.",
                    Vec::new(),
                );
            }
        }
    }
}

const DEFAULT_WORKER_CPU_LIMIT_SECONDS: u64 = 30;

fn worker_cpu_limit_seconds(limits: ResolvedLimits) -> u64 {
    limits
        .timeout_ms
        .map_or(DEFAULT_WORKER_CPU_LIMIT_SECONDS, |timeout_ms| {
            timeout_ms
                .saturating_add(999)
                .checked_div(1000)
                .unwrap_or(0)
                .saturating_add(2)
                .max(2)
        })
}

fn configure_worker_cpu_limit(command: &mut Command, soft_limit_seconds: u64) {
    use std::os::unix::process::CommandExt;

    let soft_limit = soft_limit_seconds as libc::rlim_t;
    let hard_limit = soft_limit.saturating_add(1);
    // Set the limit before sandbox-exec starts so the restriction is inherited by the worker.
    // SAFETY: `pre_exec` runs between fork and exec; the closure only calls `setrlimit`, which is async-signal-safe and does not allocate.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: soft_limit,
                rlim_max: hard_limit,
            };
            if libc::setrlimit(libc::RLIMIT_CPU, &limit) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn worker_child_observes_cpu_time_limit() {
        let start = Instant::now();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while :; do :; done"]);
        configure_worker_cpu_limit(&mut command, 1);
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn CPU-bound child");
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().expect("check CPU-bound child") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CPU-bound child exceeded its operating-system CPU limit");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.signal(), Some(libc::SIGXCPU));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

pub fn run_stdio_worker() -> Result<(), String> {
    use std::io::stdin;

    let mut input = String::new();
    stdin()
        .lock()
        .take(8 * 1024 * 1024)
        .read_line(&mut input)
        .map_err(|error| format!("Unable to read worker request: {error}"))?;
    let request: WorkerRequest =
        serde_json::from_str(&input).map_err(|error| format!("Invalid worker request: {error}"))?;
    let prepared = Prepared::new(request.tools).map_err(|error| error.to_string())?;
    let host = Arc::new(crate::host::NoTools);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let _enter = runtime.enter();
    let limits = ResolvedLimits {
        timeout_ms: None,
        max_tool_calls: request.max_tool_calls,
        max_output_bytes: request.max_output_bytes,
    };
    let result = execute(
        &request.code,
        Arc::new(prepared),
        host,
        Arc::new(Vec::new()),
        Arc::new(request.bindings),
        limits,
        request.custom_globals,
        Arc::new(AtomicBool::new(false)),
    );
    serde_json::to_writer(std::io::stdout().lock(), &WorkerMessage::Result { result })
        .map_err(|error| format!("Unable to write worker result: {error}"))?;
    use std::io::Write as _;
    std::io::stdout()
        .lock()
        .write_all(b"\n")
        .map_err(|error| format!("Unable to finish worker response: {error}"))
}
