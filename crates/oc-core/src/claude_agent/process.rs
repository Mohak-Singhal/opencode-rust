//! The `claude` process and its stdio protocol: a native port of the parts of
//! `@anthropic-ai/claude-agent-sdk` 0.3.301 that opencode uses (`ProcessTransport` and `Query`).
//!
//! - Spawn: the command line and environment `query()` builds (see [`args`] and [`final_env`]).
//! - NDJSON both ways. Our control requests (`initialize` first, then `interrupt`, `set_model`,
//!   `apply_flag_settings`, `get_context_usage`) are matched to `control_response`s by id.
//! - Claude's control requests: `hook_callback` (PreToolUse/PostToolUse → [`PendingTools`]) and
//!   `mcp_message` for the in-process `opencode` MCP server ([`ToolServer`]); anything else gets the
//!   SDK's error answer.
//! - Messages other than control traffic are delivered in order; `keep_alive`, `transcript_mirror`
//!   and `sdk_host_only` state changes are consumed.
//! - Close: end stdin, then SIGTERM after 2 s and SIGKILL 5 s later if the process is still alive (on Windows both
//!   terminate it, as Node does, and its exit reports the signal).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

use super::js;

mod options;
mod query;
mod reader;
mod tools;

pub use options::{Options, SystemPrompt, args, final_env, initialize_request, is_script};
pub use tools::{PendingTools, ToolServer};

/// The SDK version opencode bundles (`CLAUDE_AGENT_SDK_VERSION`).
pub const SDK_VERSION: &str = "0.3.301";
const STDERR_TAIL: usize = 2048;
/// `CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS` default: how long a finished run waits for `idle`.
const RUN_END_CEILING: Duration = Duration::from_millis(600_000);
const MCP_PROTOCOL: &str = "2025-11-25";
const MCP_SUPPORTED: [&str; 5] = [
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

/// `Math.random().toString(36).substring(2, 15)`.
fn request_id() -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let len = 10 + rand::random::<u8>() as usize % 3;
    (0..len)
        .map(|_| DIGITS[rand::random::<u8>() as usize % 36] as char)
        .collect()
}

/// `Te(value)`: the SDK's truthy environment check.
pub fn env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

// ---------------------------------------------------------------------------------------------
// Query
// ---------------------------------------------------------------------------------------------

enum Write {
    Line(String),
    End,
}

/// What the message reader delivers: SDK messages, then the end (with the failure, if any).
pub enum Delivered {
    Message(Value),
    End(Option<String>),
}

#[derive(Default)]
struct RunState {
    session_state: Option<String>,
    result_received: bool,
    ceiling: Option<tokio::task::AbortHandle>,
}

type Responder = oneshot::Sender<Result<Value, String>>;

pub struct Query {
    writer: mpsc::UnboundedSender<Write>,
    pending: Mutex<HashMap<String, Responder>>,
    /// Set once the reader ended: `Some(error)` rejects every later request.
    closed: Mutex<Option<String>>,
    /// The `initialize` response (`initializationResult`).
    init: watch::Receiver<Option<Result<Value, String>>>,
    messages: tokio::sync::Mutex<mpsc::UnboundedReceiver<Delivered>>,
    run: Mutex<RunState>,
    run_ended: watch::Sender<bool>,
    pid: Option<u32>,
    exited: watch::Receiver<bool>,
    cleaned: AtomicBool,
    bidirectional: bool,
    sent: AtomicBool,
}

/// What the process stage reports to the reader.
struct ProcessIo {
    stdout: Option<tokio::process::ChildStdout>,
    stderr_tail: Arc<Mutex<String>>,
    exit: watch::Receiver<Option<Exit>>,
    spawn_error: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Exit {
    Code(i32),
    Signal(i32),
}

fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("SIG{signal}"),
    };
    name.to_string()
}

fn format_tail(tail: &str) -> String {
    let len = js::utf16_len(tail);
    let cut = if len > STDERR_TAIL {
        js::utf16_suffix(tail, len - STDERR_TAIL)
    } else {
        tail.to_string()
    };
    let cut = cut.trim();
    if cut.is_empty() {
        String::new()
    } else {
        format!(". stderr: {cut}")
    }
}

fn exit_error(exit: Exit, tail: &str) -> Option<String> {
    match exit {
        Exit::Code(0) => None,
        Exit::Code(code) => Some(format!(
            "Claude Code process exited with code {code}{}",
            format_tail(tail)
        )),
        Exit::Signal(signal) => Some(format!(
            "Claude Code process terminated by signal {}{}",
            signal_name(signal),
            format_tail(tail)
        )),
    }
}

fn spawn_error(path: &str, error: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let native = !is_script(path);
    let launch = matches!(
        error.kind(),
        ErrorKind::NotFound
            | ErrorKind::PermissionDenied
            | ErrorKind::NotADirectory
            | ErrorKind::ReadOnlyFilesystem
    ) || matches!(error.raw_os_error(), Some(1 | 13 | 20 | 40 | 36 | 30));
    if !launch {
        return format!("Failed to spawn Claude Code process: {error}");
    }
    if std::path::Path::new(path).exists() {
        return if native {
            format!(
                "Claude Code native binary at {path} exists but failed to launch. This usually means the binary does not match this system's libc — e.g. spawning a musl-linked binary on a glibc Linux host fails because the musl dynamic loader (/lib/ld-musl-*) is missing. Specify a matching binary with options.pathToClaudeCodeExecutable."
            )
        } else {
            format!("Claude Code executable at {path} exists but failed to launch.")
        };
    }
    if native {
        format!(
            "Claude Code native binary not found at {path}. Please ensure Claude Code is installed via native installer or specify a valid path with options.pathToClaudeCodeExecutable."
        )
    } else {
        format!(
            "Claude Code executable not found at {path}. Is options.pathToClaudeCodeExecutable set?"
        )
    }
}

#[cfg(unix)]
fn signal(pid: u32, signal: i32) {
    // SAFETY: plain kill(2) on a child we spawned.
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

/// Windows has no signals: like Node's `child.kill(signal)` (libuv `uv_process_kill`), terminate the process and
/// remember the signal, which its exit then reports.
#[cfg(windows)]
fn signal(pid: u32, signal: i32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // Recorded first: the exit can be seen as soon as the process is gone.
    SIGNALLED.lock().insert(pid, signal);
    // SAFETY: opens, terminates and closes a handle to a child we spawned and have not reaped.
    let terminated = unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            false
        } else {
            let ok = TerminateProcess(handle, 1) != 0;
            CloseHandle(handle);
            ok
        }
    };
    if !terminated {
        SIGNALLED.lock().remove(&pid);
    }
}

/// Children `signal` terminated on Windows, with the signal their exit reports.
#[cfg(windows)]
static SIGNALLED: once_cell::sync::Lazy<Mutex<HashMap<u32, i32>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

#[cfg(not(any(unix, windows)))]
fn signal(_pid: u32, _signal: i32) {}

/// The `claude` command line and environment for `options`, with all three pipes.
fn build_command(options: &Options) -> tokio::process::Command {
    let args = args(options);
    let env = final_env(options.env.clone());
    let (command, argv) = if is_script(&options.executable) {
        let bun = options
            .bun
            .clone()
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_else(|| "bun".into());
        (
            bun,
            std::iter::once(options.executable.clone())
                .chain(args)
                .collect::<Vec<_>>(),
        )
    } else {
        (options.executable.clone(), args)
    };
    let mut cmd = tokio::process::Command::new(&command);
    cmd.args(&argv)
        .env_clear()
        .envs(&env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(false);
    if let Some(cwd) = &options.cwd {
        cmd.current_dir(cwd);
    }
    cmd
}

/// Keeps the tail of the process's stderr for exit errors.
fn spawn_stderr_tail(mut stderr: tokio::process::ChildStderr, tail: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        let mut pending: Vec<u8> = vec![];
        loop {
            match stderr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    let valid = match std::str::from_utf8(&pending) {
                        Ok(_) => pending.len(),
                        Err(e) => e.valid_up_to(),
                    };
                    let text = String::from_utf8_lossy(&pending[..valid]).into_owned();
                    pending.drain(..valid);
                    let mut tail = tail.lock();
                    tail.push_str(&text);
                    if js::utf16_len(&tail) > 2 * STDERR_TAIL {
                        let len = js::utf16_len(&tail);
                        *tail = js::utf16_suffix(&tail, len - STDERR_TAIL);
                    }
                }
            }
        }
    });
}

/// Writes queued lines to the process's stdin; `Write::End` closes it.
fn spawn_stdin_writer(
    mut stdin: Option<tokio::process::ChildStdin>,
    mut writes: mpsc::UnboundedReceiver<Write>,
) {
    tokio::spawn(async move {
        while let Some(write) = writes.recv().await {
            match write {
                Write::Line(line) => {
                    let Some(input) = stdin.as_mut() else {
                        continue;
                    };
                    if input.write_all(line.as_bytes()).await.is_err()
                        || input.flush().await.is_err()
                    {
                        stdin = None;
                    }
                }
                Write::End => {
                    if let Some(mut input) = stdin.take() {
                        let _ = input.shutdown().await;
                    }
                }
            }
        }
    });
}

/// Waits for the process to exit and reports how.
fn spawn_exit_watcher(
    mut child: tokio::process::Child,
    pid: Option<u32>,
    exit_tx: watch::Sender<Option<Exit>>,
    exited_tx: watch::Sender<bool>,
) {
    tokio::spawn(async move {
        let status = child.wait().await;
        untrack(pid);
        let exit = match status {
            #[cfg(unix)]
            Ok(status) => {
                use std::os::unix::process::ExitStatusExt;
                match (status.code(), status.signal()) {
                    (Some(code), _) => Exit::Code(code),
                    (None, Some(signal)) => Exit::Signal(signal),
                    _ => Exit::Code(0),
                }
            }
            #[cfg(windows)]
            Ok(status) => match pid.and_then(|pid| SIGNALLED.lock().remove(&pid)) {
                Some(signal) => Exit::Signal(signal),
                None => Exit::Code(status.code().unwrap_or(0)),
            },
            #[cfg(not(any(unix, windows)))]
            Ok(status) => Exit::Code(status.code().unwrap_or(0)),
            Err(_) => Exit::Code(-1),
        };
        let _ = exit_tx.send(Some(exit));
        let _ = exited_tx.send(true);
    });
}

// ---------------------------------------------------------------------------------------------
// Children killed on exit (the SDK's `Z_` tracker: SIGTERM to every live child when opencode exits)
// ---------------------------------------------------------------------------------------------

static CHILDREN: once_cell::sync::Lazy<Mutex<HashSet<u32>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashSet::new()));

#[cfg(unix)]
extern "C" fn at_exit() {
    terminate_all();
}

fn track(pid: Option<u32>) {
    #[cfg(unix)]
    {
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        REGISTERED.call_once(|| {
            // SAFETY: registers a plain function that only signals child processes.
            unsafe {
                libc::atexit(at_exit);
            }
        });
    }
    if let Some(pid) = pid {
        CHILDREN.lock().insert(pid);
    }
}

fn untrack(pid: Option<u32>) {
    if let Some(pid) = pid {
        CHILDREN.lock().remove(&pid);
    }
}

/// SIGTERM every `claude` still running (call when the server exits).
pub fn terminate_all() {
    for pid in CHILDREN.lock().drain() {
        signal(pid, 15);
    }
}
