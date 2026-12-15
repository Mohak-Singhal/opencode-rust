//! One location's daemon commands: run creation, attach/recover, output
//! reads, and stop/timeout handling (split from `daemon` for size; a
//! second `impl Place` block in a child module).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use oc_persistent_pty::{CreatePipeInput, PipeError, PipeExit, PipeLifecycle, Signal};
use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellStatus, ShellTime};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::watch;

use super::super::service::{EXITED_LIMIT, NotFound, ShellEvent, ShellLocation};
use super::{
    LOST, Place, Run, RunState, STOP_GRACE, StopReason, Stored, StoredLocation, ToolCall, now_ms,
    spawn,
};

/// The input of [`Place::create`].
pub struct CreateRun {
    pub info: ShellInfo,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub timeout: u64,
    pub tool_call: Option<ToolCall>,
    pub waited: bool,
}

impl Place {
    pub fn directory(&self) -> &str {
        &self.directory
    }

    pub fn location(&self) -> ShellLocation {
        ShellLocation {
            directory: self.directory.clone(),
            workspace_id: self.workspace_id.clone(),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<Run>> {
        self.runs.lock().get(id).cloned()
    }

    pub fn list(&self) -> Vec<Arc<Run>> {
        self.runs.lock().values().cloned().collect()
    }

    fn emit(&self, event: ShellEvent) {
        if let Some(sink) = &self.events {
            sink(event);
        }
    }

    fn persisted(&self, run: &Run) -> Metadata {
        let info = run.info.lock().clone();
        let state = run.state.lock();
        let stored = Stored {
            id: info.id,
            command: info.command,
            shell: info.shell,
            location: StoredLocation {
                directory: self.directory.clone(),
                workspace_id: self.workspace_id.clone(),
            },
            metadata: info.metadata,
            tool_call: run.tool_call.clone(),
            timeout_deadline: state.timeout_deadline,
            stop_reason: state.stop_reason,
        };
        match serde_json::to_value(stored) {
            Ok(Value::Object(map)) => map,
            _ => Metadata::new(),
        }
    }

    /// Records the command's latest timeout and stop reason in the daemon, so a restart sees them.
    async fn store(&self, run: &Run) {
        if let Err(error) = self
            .pty
            .set_pipe_metadata(run.process, self.persisted(run))
            .await
        {
            tracing::warn!(id = %run.info.lock().id, error = %error, "failed to update shell command metadata");
        }
    }

    /// `remove(id)`: forgets the command in the daemon (killing it if it still runs) before deleting its file.
    pub async fn remove(self: &Arc<Self>, id: &str) {
        self.exit_order.lock().retain(|x| x != id);
        let Some(run) = self.runs.lock().shift_remove(id) else {
            return;
        };
        {
            let mut state = run.state.lock();
            // Stop waiting first, so forgetting the process is not mistaken for losing it.
            for task in [
                state.timeout_task.take(),
                state.stopping.take(),
                state.wait.take(),
            ]
            .into_iter()
            .flatten()
            {
                task.abort();
            }
        }
        let _ = self.pty.terminate_pipe(run.process).await;
        let _ = tokio::fs::remove_file(run.file()).await;
        run.done.send_if_modified(|done| {
            if done.is_none() {
                *done = Some(Err(NotFound { id: id.to_string() }));
                true
            } else {
                false
            }
        });
        // Every shell reports exactly one exit; removing a running one ends it as killed.
        if run.running() {
            self.emit(ShellEvent::Exited {
                id: id.to_string(),
                exit: None,
                status: ShellStatus::Killed,
                location: Some(self.location()),
            });
        }
        self.emit(ShellEvent::Deleted {
            id: id.to_string(),
            location: Some(self.location()),
        });
    }

    async fn evict(self: &Arc<Self>) {
        loop {
            let oldest = {
                let order = self.exit_order.lock();
                if order.len() <= EXITED_LIMIT {
                    return;
                }
                order[0].clone()
            };
            self.remove(&oldest).await;
        }
    }

    async fn finish(
        self: &Arc<Self>,
        run: &Arc<Run>,
        status: ShellStatus,
        exit: Option<i64>,
        signal: Option<String>,
        completed: u64,
    ) {
        let id = run.info.lock().id.clone();
        // A removed command already failed its waiters and published its exit and deletion.
        if !self
            .runs
            .lock()
            .get(&id)
            .is_some_and(|current| Arc::ptr_eq(current, run))
        {
            return;
        }
        let info = {
            let mut info = run.info.lock();
            info.status = status;
            if exit.is_some() {
                info.exit = exit;
            }
            if signal.is_some() {
                info.signal = signal;
            }
            info.time.completed = Some(completed);
            info.clone()
        };
        if let Some(task) = run.state.lock().timeout_task.take() {
            task.abort();
        }
        // Resolve waiters before retention eviction, so an evicted command still reports its terminal info rather
        // than the removal's not-found.
        run.done.send_if_modified(|done| {
            if done.is_none() {
                *done = Some(Ok(info.clone()));
                true
            } else {
                false
            }
        });
        self.emit(ShellEvent::Exited {
            id: id.clone(),
            exit: info.exit,
            status,
            location: Some(self.location()),
        });
        self.exit_order.lock().push(id);
        self.evict().await;
    }

    /// `stop(run, reason)`: graceful, like spawned commands: SIGTERM, then SIGKILL if it has not exited 3 s later.
    /// The stop is recorded before this returns; the SIGTERM and the escalation run on their own, so neither
    /// interrupting the caller nor a server shutting down right after cancels them.
    pub fn stop(self: &Arc<Self>, run: &Arc<Run>, reason: ShellStatus) {
        {
            let mut state = run.state.lock();
            if state.stop_reason.is_some() || !run.running() {
                return;
            }
            state.stop_reason = Some(StopReason::of(reason));
            state.timeout_deadline = None;
        }
        let place = self.clone();
        let task_run = run.clone();
        let handle = spawn(async move {
            let run = task_run;
            place.store(&run).await;
            let _ = place.pty.signal_pipe(run.process, Signal::Term).await;
            let mut done = run.done();
            let ended = tokio::time::timeout(STOP_GRACE, done.wait_for(|done| done.is_some()))
                .await
                .is_ok();
            if !ended {
                let _ = place.pty.signal_pipe(run.process, Signal::Kill).await;
            }
        });
        run.state.lock().stopping = handle;
    }

    fn arm(self: &Arc<Self>, run: &Arc<Run>, duration: u64) {
        let place = self.clone();
        let task_run = run.clone();
        let handle = spawn(async move {
            tokio::time::sleep(Duration::from_millis(duration)).await;
            place.stop(&task_run, ShellStatus::Timeout);
        });
        run.state.lock().timeout_task = handle;
    }

    /// `timeout(run, duration)`: replaces the timeout from now; zero clears it. Ignored once the command ended or is
    /// stopping.
    pub fn timeout(self: &Arc<Self>, run: &Arc<Run>, duration: u64) {
        {
            let mut state = run.state.lock();
            if state.stop_reason.is_some() || !run.running() {
                return;
            }
            if let Some(task) = state.timeout_task.take() {
                task.abort();
            }
            state.timeout_deadline = (duration != 0).then(|| now_ms() + duration);
        }
        let place = self.clone();
        let task_run = run.clone();
        spawn(async move { place.store(&task_run).await });
        if duration != 0 {
            self.arm(run, duration);
        }
    }

    /// `attach(run, duration)`: watches the exit, and the timeout (in ms from now, none if `None`).
    fn attach(self: &Arc<Self>, run: &Arc<Run>, duration: Option<u64>) {
        let place = self.clone();
        let task_run = run.clone();
        let wait = spawn(async move {
            let run = task_run;
            let (status, exit, signal, completed) = match place.pty.wait_pipe(run.process).await {
                Ok(PipeExit {
                    exit_code,
                    signal,
                    output_lines,
                    output_error,
                    exited_at,
                    ..
                }) => {
                    let mut state = run.state.lock();
                    state.output_lines = Some(output_lines);
                    state.output_error = output_error;
                    // A stopped command reports its reason, and how the stopped process ended, as spawned ones do.
                    let status = state
                        .stop_reason
                        .map_or(ShellStatus::Exited, StopReason::status);
                    (status, exit_code.map(|c| c as i64), signal, exited_at)
                }
                // The daemon went away (and its processes with it), or forgot the process: it was killed.
                Err(error) => {
                    tracing::warn!(id = %run.info.lock().id, error = %error, "lost a shell command's process");
                    run.state.lock().killed = Some(LOST.to_string());
                    (ShellStatus::Killed, None, None, now_ms())
                }
            };
            place.finish(&run, status, exit, signal, completed).await;
        });
        run.state.lock().wait = wait;
        // A stop interrupted by a restart lost its grace period: kill now.
        if run.state.lock().stop_reason.is_some() {
            let pty = self.pty.clone();
            let process = run.process;
            let stopping = spawn(async move {
                let _ = pty.signal_pipe(process, Signal::Kill).await;
            });
            run.state.lock().stopping = stopping;
            return;
        }
        match duration {
            None => {}
            Some(duration) if duration > 0 => self.arm(run, duration),
            Some(_) => self.stop(run, ShellStatus::Timeout),
        }
    }

    /// `create(input)`: runs the command in the daemon. Fails with [`PipeError::Unavailable`] only when the daemon
    /// could not be reached or started: spawning instead is safe.
    pub async fn create(self: &Arc<Self>, input: CreateRun) -> Result<ShellInfo, PipeError> {
        let (done, _) = watch::channel(None);
        let deadline =
            (!input.waited && input.timeout > 0).then(|| input.info.time.started + input.timeout);
        let mut run = Run {
            info: Mutex::new(input.info.clone()),
            process: 0,
            tool_call: input.tool_call,
            state: Mutex::new(RunState {
                timeout_deadline: deadline,
                ..Default::default()
            }),
            done,
        };
        let created = self
            .pty
            .create_pipe(CreatePipeInput {
                program: input.info.shell.clone(),
                args: input.args,
                cwd: input.info.cwd.clone(),
                env: input.env,
                group_id: self
                    .output_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                output_path: input.info.file.clone(),
                metadata: self.persisted(&run),
            })
            .await?;
        run.process = created.id;
        {
            let mut info = run.info.lock();
            if let Some(pid) = created.pid {
                info.pid = Some(pid as u32);
            }
            // The daemon's clock, so the command reports the same start wherever it is read.
            info.time.started = created.started_at;
        }
        let run = Arc::new(run);
        let info = run.info();
        self.runs.lock().insert(info.id.clone(), run.clone());
        // Timed from now: starting the daemon may have taken a while.
        self.attach(&run, (input.timeout > 0).then_some(input.timeout));
        self.emit(ShellEvent::Created {
            info: Box::new(info.clone()),
            location: Some(self.location()),
        });
        Ok(info)
    }

    /// `recover()`: takes back this location's commands, left by a previous server. Two locations can share a
    /// project's output directory, so the location itself must match.
    pub(super) async fn recover(self: Arc<Self>) {
        let processes = match self.pty.list_pipes().await {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(error = %error, "failed to list shell commands to recover");
                Vec::new()
            }
        };
        let mut finished: Vec<Arc<Run>> = Vec::new();
        for process in processes {
            let Ok(stored) =
                serde_json::from_value::<Stored>(Value::Object(process.metadata.clone()))
            else {
                continue;
            };
            if stored.location.directory != self.directory
                || stored.location.workspace_id != self.workspace_id
                || Path::new(&process.output_path).parent() != Some(self.output_dir.as_path())
                || self.runs.lock().contains_key(&stored.id)
            {
                continue;
            }
            let running = process.lifecycle == PipeLifecycle::Running;
            let (exit, signal) = match &process.lifecycle {
                PipeLifecycle::Exited { exit_code, signal } => {
                    (exit_code.map(|c| c as i64), signal.clone())
                }
                _ => (None, None),
            };
            let status = if running {
                ShellStatus::Running
            } else {
                match (stored.stop_reason, &process.lifecycle) {
                    (Some(reason), _) => reason.status(),
                    (None, PipeLifecycle::Exited { .. }) => ShellStatus::Exited,
                    (None, _) => ShellStatus::Killed,
                }
            };
            let killed = match (&process.lifecycle, stored.stop_reason) {
                (PipeLifecycle::Failed { message }, None) => {
                    Some(format!("Command was killed: {message}"))
                }
                _ => None,
            };
            let info = ShellInfo {
                id: stored.id.clone(),
                status,
                command: stored.command.clone(),
                cwd: process.cwd.clone(),
                shell: stored.shell.clone(),
                file: process.output_path.clone(),
                pid: process.pid.map(|p| p as u32),
                exit,
                signal,
                metadata: stored.metadata.clone(),
                time: ShellTime {
                    started: process.started_at,
                    completed: (!running).then(|| process.exited_at.unwrap_or(process.started_at)),
                },
            };
            let (done, _) = watch::channel(None);
            let run = Arc::new(Run {
                info: Mutex::new(info.clone()),
                process: process.id,
                tool_call: stored.tool_call.clone(),
                state: Mutex::new(RunState {
                    timeout_deadline: stored.timeout_deadline,
                    stop_reason: stored.stop_reason,
                    output_lines: (!running).then_some(process.output_lines),
                    output_error: if running {
                        None
                    } else {
                        process.output_error.clone()
                    },
                    killed,
                    ..Default::default()
                }),
                done,
            });
            self.runs.lock().insert(stored.id.clone(), run.clone());
            if running {
                // A deadline that passed while no server ran fires at once.
                let duration = stored
                    .timeout_deadline
                    .map(|deadline| deadline.saturating_sub(now_ms()));
                self.attach(&run, duration);
                continue;
            }
            run.done.send_replace(Some(Ok(info)));
            finished.push(run);
        }
        finished.sort_by_key(|run| run.info.lock().time.completed.unwrap_or(0));
        self.exit_order
            .lock()
            .extend(finished.iter().map(|run| run.info.lock().id.clone()));
        self.evict().await;
    }
}
