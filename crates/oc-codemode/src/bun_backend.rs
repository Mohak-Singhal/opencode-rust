//! The Bun prototype backend: runs Code Mode programs and REPL session operations in sandboxed Bun worker
//! processes, pooled per backend and pinned per session, bridging tools and extensions over JSON lines.

use parking_lot::Mutex;
use serde::Serialize;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ChildStdin;
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::Value as Json;

use crate::tool_runtime::ToolEntry;

mod ops;
mod process;
mod wire;

pub(crate) use ops::{execute, execute_op_raw};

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
    /// Cell requests deposited while a sibling cell has the worker checked out: the
    /// in-flight loop forwards each line to the same worker so co-active cells share
    /// one psychoscript session instead of splitting onto a second worker.
    forward_waiters: Vec<ForwardWaiter>,
}

/// A deposited cell request awaiting forwarding by the in-flight loop.
pub(crate) struct ForwardWaiter {
    pub(crate) req_id: u64,
    pub(crate) line: Json,
    pub(crate) reply: std::sync::mpsc::Sender<Result<Json, String>>,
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
            // SAFETY: `kill` with signal 0 only checks that the pid exists and touches no memory.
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
