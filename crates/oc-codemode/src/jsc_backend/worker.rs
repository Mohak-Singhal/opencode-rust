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
    let path = match worker_executable() {
        Ok(path) => path,
        Err(error) => return failure(&error, Vec::new()),
    };
    let request = WorkerRequest {
        code: code.to_string(),
        bindings: bindings.to_vec(),
        custom_globals: custom_globals.to_vec(),
        tools: prepared.entries(),
        max_tool_calls: limits.max_tool_calls,
        max_output_bytes: limits.max_output_bytes,
    };
    // JavaScriptCore runs without ambient environment, filesystem writes, or network access.
    // Host capabilities remain in the parent and cross this boundary only through RPC.
    let sandbox = "/usr/bin/sandbox-exec";
    if !std::path::Path::new(sandbox).is_file() {
        return failure(
            "macOS sandbox-exec is required for JavaScriptCore worker isolation.",
            Vec::new(),
        );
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
            return failure(
                &format!("Unable to start the JavaScriptCore worker: {error}"),
                Vec::new(),
            );
        }
    };
    let mut child = WorkerChild(child);
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failure("JavaScriptCore worker stdin was unavailable.", Vec::new());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failure("JavaScriptCore worker stdout was unavailable.", Vec::new());
    };
    if let Err(error) = serde_json::to_writer(&mut stdin, &request)
        .and_then(|_| stdin.write_all(b"\n").map_err(serde_json::Error::io))
    {
        let _ = child.kill();
        let _ = child.wait();
        return failure(
            &format!("Unable to send the program to the JavaScriptCore worker: {error}"),
            Vec::new(),
        );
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
        let _ = child.kill();
        let _ = child.wait();
        return failure(
            "Unable to start the JavaScriptCore worker reader.",
            Vec::new(),
        );
    }

    let (completed_tx, completed_rx) = mpsc::channel();
    let mut host_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let handle = Handle::current();
    let mut worker_logs = Vec::new();
    let mut worker_log_bytes = 0usize;
    let mut worker_logs_truncated = false;

    loop {
        if cancelled.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            for task in host_tasks.drain(..) {
                task.abort();
            }
            return failure("Execution was cancelled.", Vec::new());
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let _ = child.kill();
            let _ = child.wait();
            for task in host_tasks.drain(..) {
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
                logs: (!worker_logs.is_empty()).then(|| worker_logs.clone()),
                truncated: worker_logs_truncated,
                tool_calls: Vec::new(),
            };
        }
        while let Ok((id, result)) = completed_rx.try_recv() {
            if serde_json::to_writer(&mut stdin, &WorkerResponse { id, result }).is_err()
                || stdin.write_all(b"\n").is_err()
                || stdin.flush().is_err()
            {
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
                return failure("Unable to reply to the JavaScriptCore worker.", Vec::new());
            }
        }
        host_tasks.retain(|task| !task.is_finished());
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => {
                let message = match serde_json::from_str::<WorkerMessage>(&line) {
                    Ok(message) => message,
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return failure(
                            &format!("JavaScriptCore worker sent an invalid message: {error}"),
                            Vec::new(),
                        );
                    }
                };
                match message {
                    WorkerMessage::Log { line } => {
                        let bytes = line.len().saturating_add(1);
                        if limits
                            .max_output_bytes
                            .is_none_or(|max| worker_log_bytes.saturating_add(bytes) <= max)
                        {
                            worker_log_bytes = worker_log_bytes.saturating_add(bytes);
                            worker_logs.push(line);
                        } else {
                            worker_logs_truncated = true;
                        }
                    }
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } => {
                        if method == "crypto_random" {
                            let length = payload
                                .get("length")
                                .and_then(Json::as_u64)
                                .and_then(|length| usize::try_from(length).ok())
                                .filter(|length| *length <= MAX_CRYPTO_RANDOM_BYTES);
                            let result = if let Some(length) = length {
                                let mut bytes = vec![0; length];
                                rand::rng().fill_bytes(&mut bytes);
                                json!({"ok":true,"has_value":true,"value":bytes})
                            } else {
                                json!({"ok":false,"error":"Invalid crypto random byte request."})
                            };
                            if serde_json::to_writer(&mut stdin, &WorkerResponse { id, result })
                                .is_err()
                                || stdin.write_all(b"\n").is_err()
                                || stdin.flush().is_err()
                            {
                                let _ = child.kill();
                                let _ = child.wait();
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
                            let _ = child.kill();
                            let _ = child.wait();
                            return failure(
                                &format!("Unknown JavaScriptCore worker RPC method '{method}'."),
                                Vec::new(),
                            );
                        }
                    }
                    WorkerMessage::Result { result } => {
                        for task in host_tasks.drain(..) {
                            task.abort();
                        }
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
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
                return failure(
                    &format!("Unable to read the JavaScriptCore worker result: {error}"),
                    Vec::new(),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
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
