//! Non-interactive shell command processes (`core/src/shell.ts`).
//!
//! Each command runs once, its combined stdout+stderr in `<data>/shell/<projectID>/<id>.out`, and the last 25 exited
//! commands stay observable. A local command runs in the process daemon when one is attached and its binary is
//! available (see [`super::daemon`]), so it outlives a planned server restart; otherwise, and for remote workspaces,
//! this service spawns it itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellOutput, ShellStatus, ShellTime};
use parking_lot::Mutex;
use tokio::sync::watch;

use super::daemon::{CreateRun, Daemon, Placement, Run, ToolCall};
use super::result::{ShellResult, Tail, Written, capture_start, capture_tail, capture_tail_of};

/// `Signal number → name`, as a process killed by it reports it.
pub fn signal_name(signal: i32) -> String {
    super::result::signal_name(signal)
}
use crate::host::ShellInvocation;

mod page;
mod process;
mod spawn;
#[cfg(all(test, unix))]
mod tests;

use page::*;
use process::*;

pub const EXITED_LIMIT: usize = 25;
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);
pub const DIRECTORY: &str = "shell";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound {
    pub id: String,
}

/// The location a daemon command belongs to (its events carry it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLocation {
    pub directory: String,
    pub workspace_id: Option<String>,
}

/// Bus events (`Shell.Event.*`). A daemon command's events name its location; a spawned command's leave it to the
/// sink (`None`).
#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    Created {
        info: Box<ShellInfo>,
        location: Option<ShellLocation>,
    },
    Exited {
        id: String,
        exit: Option<i64>,
        status: ShellStatus,
        location: Option<ShellLocation>,
    },
    Deleted {
        id: String,
        location: Option<ShellLocation>,
    },
}

pub type EventSink = Arc<dyn Fn(ShellEvent) + Send + Sync>;

type Done = Option<Result<ShellInfo, NotFound>>;

struct Active {
    info: Mutex<ShellInfo>,
    file: PathBuf,
    size: AtomicU64,
    newlines: AtomicU64,
    /// Byte offsets where the last two lines start, so a truncation notice can size a cut-off line. Updated with
    /// `size` and `newlines` while the output file's lock is held.
    line_starts: Mutex<[u64; 2]>,
    done: watch::Sender<Done>,
    deadline: watch::Sender<Option<tokio::time::Instant>>,
    /// A recorded stop (`Shell.stop`): the status the command ends with once it exits. Wakes the manager to kill it.
    stop: watch::Sender<Option<ShellStatus>>,
    /// How the command ended and when (`ended`): the process exit, the timeout and a stop race to record it, and the
    /// first wins. A stop is recorded when it is asked for, so the command reports it even if the process exits (or
    /// its exit is observed) before the kill.
    ended: Mutex<Option<(ShellStatus, u64)>>,
    pid: Option<u32>,
    /// The Job Object holding the command and everything it starts, which stops them all at once.
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

pub struct ShellService {
    data: PathBuf,
    commands: Mutex<HashMap<String, Arc<Active>>>,
    exit_order: Mutex<Vec<String>>,
    events: Option<EventSink>,
    /// The process daemon's commands, once a server attached the daemon.
    daemon: std::sync::OnceLock<Arc<Daemon>>,
}

/// A command this service knows: spawned here, or run by the daemon.
enum Command {
    Spawned(Arc<Active>),
    Daemon(Arc<super::daemon::Place>, Arc<Run>),
}

impl Active {
    /// Records how the command ended, unless something already did; returns whether this did (`end`).
    fn end(&self, status: ShellStatus) -> bool {
        let mut ended = self.ended.lock();
        if ended.is_some() {
            return false;
        }
        *ended = Some((status, crate::util::now_ms()));
        true
    }
}

impl ShellService {
    /// `data` = global data dir.
    pub fn new(data: PathBuf, events: Option<EventSink>) -> Arc<Self> {
        Arc::new(Self {
            data,
            commands: Mutex::new(HashMap::new()),
            exit_order: Mutex::new(Vec::new()),
            events,
            daemon: std::sync::OnceLock::new(),
        })
    }

    /// Runs local commands in the process daemon from now on (when its binary is available). Once per service.
    pub fn attach_daemon(&self, pty: oc_persistent_pty::PersistentPty) {
        let _ = self
            .daemon
            .set(Daemon::new(pty, self.data.clone(), self.events.clone()));
    }

    pub fn daemon(&self) -> Option<&Arc<Daemon>> {
        self.daemon.get()
    }

    /// `handoffPrepared`: whether the server is handing its daemon commands over to the next one, which takes them
    /// over; a command a call or job is dropped from must then keep running.
    pub fn handoff_prepared(&self) -> bool {
        self.daemon
            .get()
            .is_some_and(|daemon| daemon.handoff_prepared())
    }

    /// Takes back the commands the daemon still runs for a location (once per server); a no-op without a daemon or
    /// for a remote workspace.
    pub async fn recover(&self, directory: &str, workspace_id: Option<&str>, project_id: &str) {
        if let Some(daemon) = self.daemon.get()
            && workspace_id.is_none()
        {
            daemon.at(directory, workspace_id, project_id).await;
        }
    }

    /// `byToolCall`: the daemon command a tool call started, while it is known here.
    pub fn by_tool_call(&self, call: &ToolCall) -> Option<ShellInfo> {
        self.daemon
            .get()
            .and_then(|daemon| daemon.by_tool_call(call))
    }

    /// The location of a daemon command (spawned commands have none recorded here).
    pub fn location_of(&self, id: &str) -> Option<ShellLocation> {
        self.daemon
            .get()
            .and_then(|daemon| daemon.find(id))
            .map(|(place, _)| place.location())
    }

    fn lookup(&self, id: &str) -> Option<Command> {
        if let Some(active) = self.commands.lock().get(id).cloned() {
            return Some(Command::Spawned(active));
        }
        let (place, run) = self.daemon.get()?.find(id)?;
        Some(Command::Daemon(place, run))
    }

    pub fn output_dir(&self, project_id: &str) -> PathBuf {
        self.data.join(DIRECTORY).join(project_id)
    }

    fn emit(&self, event: ShellEvent) {
        if let Some(sink) = &self.events {
            sink(event);
        }
    }

    fn require(&self, id: &str) -> Result<Arc<Active>, NotFound> {
        self.commands
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| NotFound { id: id.to_string() })
    }

    fn remove_command(&self, id: &str) {
        self.exit_order.lock().retain(|x| x != id);
        let Some(command) = self.commands.lock().remove(id) else {
            return;
        };
        let _ = command.deadline.send(None);
        let running = command.info.lock().status == ShellStatus::Running;
        if running {
            kill_tree(&command);
        }
        // Every shell reports exactly one exit; removing a running one ends it as killed (ce15cd882).
        if running {
            self.emit(ShellEvent::Exited {
                id: id.to_string(),
                exit: None,
                status: ShellStatus::Killed,
                location: None,
            });
        }
        command.done.send_if_modified(|done| {
            if done.is_none() {
                *done = Some(Err(NotFound { id: id.to_string() }));
                true
            } else {
                false
            }
        });
        let _ = std::fs::remove_file(&command.file);
        self.emit(ShellEvent::Deleted {
            id: id.to_string(),
            location: None,
        });
    }

    /// Forgets a command and deletes its file; a running one is killed. A daemon command is forgotten in the
    /// daemon first (on a task of its own, so it completes whoever waits).
    pub fn remove(&self, id: &str) -> Result<(), NotFound> {
        match self
            .lookup(id)
            .ok_or_else(|| NotFound { id: id.to_string() })?
        {
            Command::Spawned(_) => self.remove_command(id),
            Command::Daemon(place, _) => {
                let id = id.to_string();
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(async move { place.remove(&id).await });
                }
            }
        }
        Ok(())
    }

    /// Running commands only.
    pub fn list(&self) -> Vec<ShellInfo> {
        let mut list: Vec<ShellInfo> = self
            .commands
            .lock()
            .values()
            .map(|c| c.info.lock().clone())
            .collect();
        if let Some(daemon) = self.daemon.get() {
            for place in daemon.places() {
                list.extend(place.list().iter().map(|run| run.info()));
            }
        }
        list.retain(|i| i.status == ShellStatus::Running);
        list
    }

    pub fn get(&self, id: &str) -> Result<ShellInfo, NotFound> {
        match self
            .lookup(id)
            .ok_or_else(|| NotFound { id: id.to_string() })?
        {
            Command::Spawned(active) => Ok(active.info.lock().clone()),
            Command::Daemon(_, run) => Ok(run.info()),
        }
    }

    pub async fn wait(&self, id: &str) -> Result<ShellInfo, NotFound> {
        let mut rx = match self
            .lookup(id)
            .ok_or_else(|| NotFound { id: id.to_string() })?
        {
            Command::Spawned(active) => active.done.subscribe(),
            Command::Daemon(_, run) => run.done(),
        };
        loop {
            if let Some(done) = rx.borrow().clone() {
                return done;
            }
            if rx.changed().await.is_err() {
                return Err(NotFound { id: id.to_string() });
            }
        }
    }

    /// Replace the running command's timeout from now; zero clears it.
    pub fn timeout(&self, id: &str, duration_ms: u64) -> Result<ShellInfo, NotFound> {
        if let Some(Command::Daemon(place, run)) = self.lookup(id) {
            place.timeout(&run, duration_ms);
            return Ok(run.info());
        }
        let command = self.require(id)?;
        let info = command.info.lock().clone();
        if info.status != ShellStatus::Running {
            return Ok(info);
        }
        let _ = command.deadline.send(
            (duration_ms > 0)
                .then(|| tokio::time::Instant::now() + Duration::from_millis(duration_ms)),
        );
        Ok(info)
    }

    /// Stops every running command for server teardown, then waits up to four seconds for the exits. Commands stop
    /// through the same lifecycle as `Shell.stop` (daemon pipes included), and the bounded wait stays inside the
    /// server's shutdown deadline. Safe to call more than once; an already stopped command is ignored.
    pub async fn shutdown(&self) -> usize {
        let running = self.list();
        for info in &running {
            let _ = self.stop(&info.id, ShellStatus::Killed);
        }
        let waits = running.iter().map(|info| async {
            let _ = tokio::time::timeout(Duration::from_secs(4), self.wait(&info.id)).await;
        });
        futures::future::join_all(waits).await;
        running.len()
    }

    /// Stops a running command gracefully (SIGTERM, then SIGKILL after 3 s) without forgetting it: it ends with the
    /// given status (`Killed`, or `Timeout`) and stays observable, file included, until retention evicts it. Returns
    /// at once; [`ShellService::wait`] observes the exit. Ignored once the command has ended or is already stopping
    /// (`Shell.stop`, 2.3.0).
    pub fn stop(&self, id: &str, reason: ShellStatus) -> Result<ShellInfo, NotFound> {
        if let Some(Command::Daemon(place, run)) = self.lookup(id) {
            place.stop(&run, reason);
            return Ok(run.info());
        }
        let command = self.require(id)?;
        let info = command.info.lock().clone();
        if info.status != ShellStatus::Running {
            return Ok(info);
        }
        if !command.end(reason) {
            return Ok(info);
        }
        command.stop.send_if_modified(|stop| {
            if stop.is_some() {
                return false;
            }
            *stop = Some(reason);
            true
        });
        Ok(info)
    }

    /// Output page by byte cursor. A page never splits a UTF-8 character: it starts after the rest of one the cursor
    /// cut, and ends before one the limit would cut, holding back a valid prefix at the end of a running command's
    /// output (#63984).
    pub fn output(
        &self,
        id: &str,
        cursor: Option<u64>,
        limit: Option<u64>,
    ) -> Result<ShellOutput, NotFound> {
        let (running, size, file) = match self
            .lookup(id)
            .ok_or_else(|| NotFound { id: id.to_string() })?
        {
            Command::Spawned(command) => (
                command.info.lock().status == ShellStatus::Running,
                command.size.load(Ordering::SeqCst),
                command.file.clone(),
            ),
            // A daemon command's file is the only record of its output, so its size is the file's; a missing file
            // is empty.
            Command::Daemon(_, run) => {
                let file = run.file();
                (
                    run.info().status == ShellStatus::Running,
                    file_size(&file),
                    file,
                )
            }
        };
        let cursor = cursor.unwrap_or(0);
        let limit = limit.unwrap_or(65536);
        if cursor >= size {
            return Ok(ShellOutput {
                output: String::new(),
                cursor: size,
                size,
                truncated: false,
            });
        }
        let start = cursor;
        if limit == 0 {
            return Ok(ShellOutput {
                output: String::new(),
                cursor: start,
                size,
                truncated: false,
            });
        }
        // A UTF-8 character can straddle either edge by up to three bytes.
        let offset = start.saturating_sub(3);
        let bytes = read_range(
            &file,
            offset,
            size.min(start.saturating_add(limit).saturating_add(3)) - offset,
        )
        .unwrap_or_default();
        let (output, cursor) = output_page(&bytes, offset, start, limit, running);
        Ok(ShellOutput {
            output,
            cursor,
            size,
            truncated: false,
        })
    }

    /// Terminal state and bounded tail.
    pub async fn result(
        &self,
        started: &ShellInfo,
        max_lines: usize,
        max_bytes: usize,
    ) -> ShellResult {
        self.result_within(started, None, max_lines, max_bytes)
            .await
    }

    /// [`ShellService::result`]; with `wait`, stops waiting for the exit after that long and returns the output so
    /// far, still running.
    pub async fn result_within(
        &self,
        started: &ShellInfo,
        wait: Option<Duration>,
        max_lines: usize,
        max_bytes: usize,
    ) -> ShellResult {
        let ended = match wait {
            None => Some(self.wait(&started.id).await),
            Some(limit) => tokio::time::timeout(limit, self.wait(&started.id))
                .await
                .ok(),
        };
        let ended = match ended {
            Some(ended) => ended,
            None => self.get(&started.id),
        };
        let info = match ended {
            Ok(info) => info,
            Err(_) => {
                let mut info = started.clone();
                info.status = ShellStatus::Killed;
                info.time.completed = Some(crate::util::now_ms());
                info
            }
        };
        let capture = match self.lookup(&info.id) {
            None => None,
            Some(Command::Spawned(command)) => {
                let written = Written {
                    size: command.size.load(Ordering::SeqCst),
                    newlines: command.newlines.load(Ordering::SeqCst),
                    line_starts: *command.line_starts.lock(),
                };
                // Read the byte before the window too, to tell whether the window starts on a line boundary.
                let before = capture_start(written.size, max_bytes).saturating_sub(1);
                let window =
                    read_range(&command.file, before, written.size - before).unwrap_or_default();
                Some(capture_tail(
                    &window, written, max_lines, max_bytes, &info.file,
                ))
            }
            Some(Command::Daemon(_, run)) => {
                Some(daemon_capture(&run, &info.file, max_lines, max_bytes))
            }
        };
        ShellResult { info, capture }
    }

    /// Hourly sweep of `<data>/shell/*/sh_*.out` files older than 7 days.
    pub fn cleanup(data: &Path) {
        crate::tool_output::retention_cleanup(&Self::output_files(data), RETENTION);
    }

    /// [`ShellService::cleanup`], keeping the files of commands the daemon still runs and forgetting finished
    /// daemon processes whose file is gone or that ended long ago (`Shell.cleanup`). Never starts the daemon.
    pub async fn cleanup_all(&self) {
        match self.daemon.get() {
            Some(daemon) => daemon.cleanup(RETENTION).await,
            None => {
                let data = self.data.clone();
                let _ = tokio::task::spawn_blocking(move || Self::cleanup(&data)).await;
            }
        }
    }

    /// Every `<data>/shell/*/sh_*.out` file.
    pub fn output_files(data: &Path) -> Vec<PathBuf> {
        let directory = data.join(DIRECTORY);
        let re = regex::Regex::new(r"^sh_[0-9a-f]{12}.*\.out$").unwrap();
        let mut files = Vec::new();
        if let Ok(projects) = std::fs::read_dir(&directory) {
            for project in projects
                .flatten()
                .filter(|p| p.file_type().map(|t| t.is_dir()).unwrap_or(false))
            {
                if let Ok(entries) = std::fs::read_dir(project.path()) {
                    for entry in entries.flatten() {
                        if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
                            && re.is_match(&entry.file_name().to_string_lossy())
                        {
                            files.push(entry.path());
                        }
                    }
                }
            }
        }
        files
    }
}
