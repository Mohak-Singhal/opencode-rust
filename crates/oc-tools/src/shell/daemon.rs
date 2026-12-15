//! Shell commands run by the process daemon (`core/src/shell.ts` `daemonLayer`, 2.3.1).
//!
//! A local command (a location without a workspace) runs in the `opencode-pty` daemon as a pipe process when the
//! daemon's binary is available, so it outlives a planned server restart: the next server takes it back. The daemon
//! writes and counts the output file; what a server needs to take the command back (its shell ID, command, location,
//! tool call, timeout deadline and stop reason) is stored with the process as its metadata (`Stored`).
//!
//! The commands belong to the server, not to the location that started them, grouped by location (`Place`). The
//! first use of a location in a server takes its commands back from the daemon (`recover`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use indexmap::IndexMap;
use oc_persistent_pty::{PersistentPty, PipeInfo, PipeLifecycle};
use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellStatus};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::service::{EventSink, NotFound};

/// `STOP_GRACE`: SIGTERM, then SIGKILL this long after.
pub const STOP_GRACE: Duration = Duration::from_secs(3);
/// `LOST`: what a command reports when the daemon went away (and its processes with it) or forgot it.
pub const LOST: &str = "Command was killed: the process daemon stopped";
/// `COUNT_NEWLINES_LIMIT`: the largest file whose lines a result counts when the daemon did not report them.
pub const COUNT_NEWLINES_LIMIT: u64 = 16 * 1024 * 1024;

/// The tool call that started a command, so a server that took it over can settle it (`Shell.ToolCall`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "assistantMessageID")]
    pub assistant_message_id: String,
    #[serde(rename = "callID")]
    pub call_id: String,
}

/// Where a command runs and who waits on it (`Shell.create` input beyond the invocation).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Placement {
    /// The location's project (its output directory `<data>/shell/<projectID>`).
    pub project_id: String,
    /// The location's directory; relative working directories resolve against it.
    pub directory: String,
    pub workspace_id: Option<String>,
    pub tool_call: Option<ToolCall>,
    /// A call waits on the command. A server that takes the command over moves it to the background, which clears
    /// its timeout, so its deadline is not kept for a restart.
    pub waited: bool,
}

/// `Stored`: what a server needs to take a daemon-run command back after a restart, kept in the daemon's metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stored {
    id: String,
    command: String,
    shell: String,
    location: StoredLocation,
    metadata: Metadata,
    #[serde(rename = "toolCall", default, skip_serializing_if = "Option::is_none")]
    tool_call: Option<ToolCall>,
    #[serde(
        rename = "timeoutDeadline",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "js_millis"
    )]
    timeout_deadline: Option<u64>,
    #[serde(
        rename = "stopReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    stop_reason: Option<StopReason>,
}

/// A JS millisecond timestamp (any number).
fn js_millis<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let value = Option::<f64>::deserialize(deserializer)?;
    Ok(value.map(|v| v.max(0.0) as u64))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct StoredLocation {
    directory: String,
    #[serde(
        rename = "workspaceID",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    workspace_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StopReason {
    Timeout,
    Killed,
}

impl StopReason {
    fn status(self) -> ShellStatus {
        match self {
            StopReason::Timeout => ShellStatus::Timeout,
            StopReason::Killed => ShellStatus::Killed,
        }
    }

    fn of(status: ShellStatus) -> StopReason {
        if status == ShellStatus::Timeout {
            StopReason::Timeout
        } else {
            StopReason::Killed
        }
    }
}

type Done = Option<Result<ShellInfo, NotFound>>;

#[derive(Default)]
struct RunState {
    /// When a restart should stop it (ms since the epoch). Unset while a call waits on it: that call's timeout dies
    /// with this server.
    timeout_deadline: Option<u64>,
    stop_reason: Option<StopReason>,
    /// From the exit: newlines in the file, and why the daemon stopped writing it early.
    output_lines: Option<u64>,
    output_error: Option<String>,
    /// Why it was killed without a signal of its own.
    killed: Option<String>,
    timeout_task: Option<AbortHandle>,
    stopping: Option<AbortHandle>,
    wait: Option<AbortHandle>,
}

/// `Run`: a command the process daemon runs.
pub struct Run {
    info: Mutex<ShellInfo>,
    process: u64,
    tool_call: Option<ToolCall>,
    state: Mutex<RunState>,
    done: watch::Sender<Done>,
}

impl Run {
    pub fn info(&self) -> ShellInfo {
        self.info.lock().clone()
    }

    pub fn done(&self) -> watch::Receiver<Done> {
        self.done.subscribe()
    }

    pub fn file(&self) -> PathBuf {
        PathBuf::from(&self.info.lock().file)
    }

    /// The exit's line count, when the daemon reported it.
    pub fn output_lines(&self) -> Option<u64> {
        self.state.lock().output_lines
    }

    pub fn output_error(&self) -> Option<String> {
        self.state.lock().output_error.clone()
    }

    pub fn killed(&self) -> Option<String> {
        self.state.lock().killed.clone()
    }

    fn running(&self) -> bool {
        self.info.lock().status == ShellStatus::Running
    }
}

/// One location's daemon commands.
pub struct Place {
    pty: PersistentPty,
    events: Option<EventSink>,
    directory: String,
    workspace_id: Option<String>,
    output_dir: PathBuf,
    runs: Mutex<IndexMap<String, Arc<Run>>>,
    exit_order: Mutex<Vec<String>>,
    recovered: Mutex<Option<Shared<BoxFuture<'static, ()>>>>,
}

/// The process daemon's shell commands, owned by the server and grouped by location (`Shell.Daemon`).
pub struct Daemon {
    pty: PersistentPty,
    data: PathBuf,
    events: Option<EventSink>,
    places: Mutex<HashMap<String, Arc<Place>>>,
}

fn now_ms() -> u64 {
    crate::util::now_ms()
}

/// Runs `future` on the current runtime, if any (a drop during shutdown may have none).
fn spawn<F: std::future::Future<Output = ()> + Send + 'static>(future: F) -> Option<AbortHandle> {
    tokio::runtime::Handle::try_current()
        .ok()
        .map(|runtime| runtime.spawn(future).abort_handle())
}

impl Daemon {
    pub fn new(pty: PersistentPty, data: PathBuf, events: Option<EventSink>) -> Arc<Self> {
        Arc::new(Daemon {
            pty,
            data,
            events,
            places: Mutex::new(HashMap::new()),
        })
    }

    pub fn pty(&self) -> &PersistentPty {
        &self.pty
    }

    /// Whether commands can run in the daemon now.
    pub fn available(&self) -> bool {
        self.pty.pipes_available()
    }

    /// `handoffPrepared`: the server is handing its daemon commands over to the next one.
    pub fn handoff_prepared(&self) -> bool {
        self.pty.handoff_prepared()
    }

    /// `at(location)`: a location's commands. The first call for a location in this server takes its commands back
    /// from the daemon; every caller waits for that.
    pub async fn at(
        self: &Arc<Self>,
        directory: &str,
        workspace_id: Option<&str>,
        project_id: &str,
    ) -> Arc<Place> {
        let key = format!("{directory}\0{}", workspace_id.unwrap_or_default());
        let place = {
            let mut places = self.places.lock();
            places
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(Place {
                        pty: self.pty.clone(),
                        events: self.events.clone(),
                        directory: directory.to_string(),
                        workspace_id: workspace_id.map(str::to_string),
                        output_dir: self.data.join(super::service::DIRECTORY).join(project_id),
                        runs: Mutex::new(IndexMap::new()),
                        exit_order: Mutex::new(Vec::new()),
                        recovered: Mutex::new(None),
                    })
                })
                .clone()
        };
        // The recovery runs on its own task, so a caller's interrupt never leaves the place half recovered.
        let recovered = place
            .recovered
            .lock()
            .get_or_insert_with(|| {
                let place = place.clone();
                let task = tokio::spawn(async move { place.recover().await });
                async move {
                    let _ = task.await;
                }
                .boxed()
                .shared()
            })
            .clone();
        recovered.await;
        place
    }

    /// Every place known to this server.
    pub fn places(&self) -> Vec<Arc<Place>> {
        self.places.lock().values().cloned().collect()
    }

    /// The command with this shell ID, and its place.
    pub fn find(&self, id: &str) -> Option<(Arc<Place>, Arc<Run>)> {
        self.places().into_iter().find_map(|place| {
            let run = place.runs.lock().get(id).cloned()?;
            Some((place, run))
        })
    }

    /// `byToolCall`: the command a tool call started, while it is known here (including one taken back after a
    /// restart).
    pub fn by_tool_call(&self, call: &ToolCall) -> Option<ShellInfo> {
        self.places().into_iter().find_map(|place| {
            place
                .runs
                .lock()
                .values()
                .find(|run| run.tool_call.as_ref() == Some(call))
                .map(|run| run.info())
        })
    }

    /// `Shell.cleanup` over the daemon: never starts it. A command it still runs keeps its file; a finished one whose
    /// file expired is deleted, and a finished process whose file is gone, or that ended long ago, is forgotten.
    pub async fn cleanup(&self, retention: Duration) {
        let processes: HashMap<String, PipeInfo> = match self.pty.list_pipes().await {
            Ok(list) => list
                .into_iter()
                .map(|p| (p.output_path.clone(), p))
                .collect(),
            Err(_) => HashMap::new(),
        };
        let files: Vec<PathBuf> = super::service::ShellService::output_files(&self.data)
            .into_iter()
            .filter(|file| {
                processes
                    .get(&file.to_string_lossy().into_owned())
                    .is_none_or(|p| p.lifecycle != PipeLifecycle::Running)
            })
            .collect();
        crate::tool_output::retention_cleanup(&files, retention);
        let cutoff = now_ms().saturating_sub(retention.as_millis() as u64);
        for process in processes.values() {
            if process.lifecycle == PipeLifecycle::Running {
                continue;
            }
            let stale = process.exited_at.unwrap_or(process.started_at) < cutoff;
            let exists = match std::fs::symlink_metadata(&process.output_path) {
                Ok(_) => true,
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            };
            if !stale && exists {
                continue;
            }
            let _ = self.pty.terminate_pipe(process.id).await;
        }
    }
}

mod place;

pub use place::CreateRun;
