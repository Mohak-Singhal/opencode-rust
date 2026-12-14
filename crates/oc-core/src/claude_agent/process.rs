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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

use super::convert::{self, ToolResult};
use super::js;

mod options;
mod reader;
mod tools;

pub use options::{Options, SystemPrompt, args, final_env, initialize_request, is_script};
use reader::Handlers;
use tools::McpReply;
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

impl Query {
    /// `query({prompt, options})`: spawns `claude` and writes `initialize`.
    pub fn start(options: Options) -> Arc<Query> {
        // The SDK version is injected into this child by `final_env`; do not mutate the
        // parent process environment from a potentially concurrent runtime task.
        let args = args(&options);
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
        let (exit_tx, exit_rx) = watch::channel(None);
        let (exited_tx, exited_rx) = watch::channel(false);
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let (writer, mut writes) = mpsc::unbounded_channel::<Write>();
        let (io, pid) = match cmd.spawn() {
            Err(error) => {
                let _ = exit_tx.send(Some(Exit::Code(-1)));
                let _ = exited_tx.send(true);
                (
                    ProcessIo {
                        stdout: None,
                        stderr_tail: stderr_tail.clone(),
                        exit: exit_rx,
                        spawn_error: Some(spawn_error(&options.executable, &error)),
                    },
                    None,
                )
            }
            Ok(mut child) => {
                let pid = child.id();
                track(pid);
                let stdout = child.stdout.take();
                let mut stdin = child.stdin.take();
                if let Some(mut stderr) = child.stderr.take() {
                    let tail = stderr_tail.clone();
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
                                    let text =
                                        String::from_utf8_lossy(&pending[..valid]).into_owned();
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
                (
                    ProcessIo {
                        stdout,
                        stderr_tail: stderr_tail.clone(),
                        exit: exit_rx,
                        spawn_error: None,
                    },
                    pid,
                )
            }
        };
        let (init_tx, init_rx) = watch::channel(None);
        let (messages_tx, messages_rx) = mpsc::unbounded_channel();
        let query = Arc::new(Query {
            writer,
            pending: Mutex::new(HashMap::new()),
            closed: Mutex::new(None),
            init: init_rx,
            messages: tokio::sync::Mutex::new(messages_rx),
            run: Mutex::new(RunState::default()),
            run_ended: watch::channel(false).0,
            pid,
            exited: exited_rx,
            cleaned: AtomicBool::new(false),
            bidirectional: options.hooks.is_some() || options.tools.is_some(),
            sent: AtomicBool::new(false),
        });
        // `initialize` is always the first line written.
        let init = query.request_value(initialize_request(&options));
        tokio::spawn(async move {
            let _ = init_tx.send(Some(init.await));
        });
        let handlers = Arc::new(Handlers {
            pending: options.hooks.clone(),
            server: options.tools.clone(),
            inflight: Mutex::new(HashMap::new()),
        });
        let reader = query.clone();
        tokio::spawn(async move { reader.read(io, handlers, messages_tx).await });
        query
    }

    fn write(&self, value: &Value) {
        let _ = self
            .writer
            .send(Write::Line(format!("{}\n", js::stringify(value))));
    }

    /// Sends a control request; resolves with Claude's `response` payload (`{}` when it has none).
    fn request_value(
        &self,
        request: Value,
    ) -> impl std::future::Future<Output = Result<Value, String>> + Send + 'static {
        let id = request_id();
        let (tx, rx) = oneshot::channel();
        let closed = self.closed.lock().clone();
        if closed.is_none() {
            self.pending.lock().insert(id.clone(), tx);
            self.write(&json!({ "request_id": id, "type": "control_request", "request": request }));
        }
        async move {
            if let Some(error) = closed {
                return Err(error);
            }
            match rx.await {
                Ok(result) => result,
                Err(_) => Err("Query closed before response received".into()),
            }
        }
    }

    pub async fn request(&self, request: Value) -> Result<Value, String> {
        self.request_value(request).await
    }

    /// `initializationResult()`.
    pub async fn initialization(&self) -> Result<Value, String> {
        let mut init = self.init.clone();
        loop {
            if let Some(result) = init.borrow_and_update().clone() {
                return result;
            }
            if init.changed().await.is_err() {
                return Err("Query closed before response received".into());
            }
        }
    }

    /// Writes a prompt message (`streamInput`: `verbatimPrompts` adds `client_composed`).
    pub fn send_user(&self, message: Value) {
        let mut message = message;
        if let Some(o) = message.as_object_mut() {
            o.insert("client_composed".into(), json!(true));
        }
        {
            let mut run = self.run.lock();
            run.result_received = false;
            if let Some(ceiling) = run.ceiling.take() {
                ceiling.abort();
            }
        }
        self.run_ended.send_replace(false);
        self.sent.store(true, Ordering::SeqCst);
        self.write(&message);
    }

    /// Whether a prompt message was written (`streamInput` counted one).
    pub fn sent_input(&self) -> bool {
        self.sent.load(Ordering::SeqCst)
    }

    /// The next delivered message; `None` once the end was taken.
    pub async fn next(&self) -> Option<Delivered> {
        self.messages.lock().await.recv().await
    }

    /// `waitForRunEnd`: resolves once the last turn's result was followed by `idle` (or immediately
    /// for a query without hooks or tools).
    pub async fn wait_run_end(&self) {
        if !self.bidirectional {
            return;
        }
        let mut ended = self.run_ended.subscribe();
        loop {
            if *ended.borrow_and_update() || self.cleaned.load(Ordering::SeqCst) {
                return;
            }
            if ended.changed().await.is_err() {
                return;
            }
        }
    }

    /// `transport.endInput()`.
    pub fn end_input(&self) {
        let _ = self.writer.send(Write::End);
    }

    /// Whether the process has exited.
    pub fn exited(&self) -> bool {
        *self.exited.borrow()
    }

    /// Waits for the process to exit.
    pub async fn wait_exit(&self) {
        let mut exited = self.exited.clone();
        while !*exited.borrow_and_update() {
            if exited.changed().await.is_err() {
                return;
            }
        }
    }

    /// `Query.close()` / `transport.close()`: end stdin and, if the process is still alive after
    /// 2 s, SIGTERM it (SIGKILL 5 s later).
    pub fn close(&self) {
        self.cleanup(None);
        self.end_input();
        let Some(pid) = self.pid else { return };
        if self.exited() {
            return;
        }
        let exited = self.exited.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2000)).await;
            if *exited.borrow() {
                return;
            }
            signal(pid, 15);
            tokio::time::sleep(Duration::from_millis(5000)).await;
            if !*exited.borrow() {
                signal(pid, 9);
            }
        });
    }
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
