//! Starting commands: `create` routes an invocation to the process daemon or to `spawn`, which runs
//! it here and captures its output to the command's file.

use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellStatus, ShellTime};
use parking_lot::Mutex;
use tokio::sync::watch;

use super::page::resolve;
use super::process::kill_tree;
#[cfg(windows)]
use super::process::windows_job;
#[cfg(unix)]
use super::signal_name;
use super::{Active, EXITED_LIMIT, ShellEvent, ShellService};
use crate::host::ShellInvocation;
use crate::shell::daemon::{CreateRun, Placement};

impl ShellService {
    /// `create(input)`: runs a prepared invocation in the daemon when it is attached and available and the location
    /// has no workspace, else spawns it here. Only a daemon that could not be reached or started falls back to
    /// spawning; a request the daemon rejected (or whose reply was lost, so it may have run) fails.
    pub async fn create(
        self: &Arc<Self>,
        invocation: &ShellInvocation,
        metadata: Metadata,
        placement: &Placement,
    ) -> Result<ShellInfo, String> {
        let mut invocation = invocation.clone();
        // Absolute for local commands, so the command reports the same cwd wherever it runs.
        if placement.workspace_id.is_none() {
            invocation.cwd = resolve(&placement.directory, &invocation.cwd);
        }
        let daemon = self
            .daemon
            .get()
            .filter(|daemon| placement.workspace_id.is_none() && daemon.available())
            .cloned();
        if let Some(daemon) = daemon {
            let place = daemon
                .at(&placement.directory, None, &placement.project_id)
                .await;
            let id = oc_schema::id::shell();
            let dir = self.output_dir(&placement.project_id);
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|e| e.to_string())?;
            let info = ShellInfo {
                id: id.clone(),
                status: ShellStatus::Running,
                command: invocation.command.clone(),
                cwd: invocation.cwd.clone(),
                shell: invocation.shell.clone(),
                file: dir.join(format!("{id}.out")).to_string_lossy().into_owned(),
                pid: None,
                exit: None,
                signal: None,
                metadata: metadata.clone(),
                time: ShellTime {
                    started: crate::util::now_ms(),
                    completed: None,
                },
            };
            let created = place
                .create(CreateRun {
                    info,
                    args: crate::shell::select::args(&invocation.shell, &invocation.command),
                    // The daemon replaces the environment, so variables removed by hooks stay removed.
                    env: invocation.env.clone(),
                    timeout: invocation.timeout,
                    tool_call: placement.tool_call.clone(),
                    waited: placement.waited,
                })
                .await;
            match created {
                Ok(info) => return Ok(info),
                Err(oc_persistent_pty::PipeError::Unavailable(error)) => {
                    tracing::warn!(error = %error, "process daemon unavailable; spawning shell command instead");
                }
                // The daemon may have run it: never run it again here.
                Err(error) => return Err(error.to_string()),
            }
        }
        self.spawn(&invocation, metadata, &placement.project_id)
            .await
    }

    /// Spawn a prepared invocation. Returns once the process is registered.
    pub async fn spawn(
        self: &Arc<Self>,
        invocation: &ShellInvocation,
        metadata: Metadata,
        project_id: &str,
    ) -> Result<ShellInfo, String> {
        let id = oc_schema::id::shell();
        let dir = self.output_dir(project_id);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| e.to_string())?;
        let file = dir.join(format!("{id}.out"));
        let (child, reader) = start_process(invocation)?;
        let pid = child.id();
        #[cfg(windows)]
        let job = child
            .raw_handle()
            .and_then(|process| windows_job::Job::assign(process as _));
        let info = ShellInfo {
            id: id.clone(),
            status: ShellStatus::Running,
            command: invocation.command.clone(),
            cwd: invocation.cwd.clone(),
            shell: invocation.shell.clone(),
            file: file.to_string_lossy().into_owned(),
            pid,
            exit: None,
            signal: None,
            metadata,
            time: ShellTime {
                started: crate::util::now_ms(),
                completed: None,
            },
        };
        let (done, _) = watch::channel(None);
        let (deadline, deadline_rx) = watch::channel(None);
        let (stop, stop_rx) = watch::channel(None);
        let active = Arc::new(Active {
            info: Mutex::new(info.clone()),
            file: file.clone(),
            size: AtomicU64::new(0),
            newlines: AtomicU64::new(0),
            line_starts: Mutex::new([0, 0]),
            done,
            deadline,
            stop,
            ended: Mutex::new(None),
            pid,
            #[cfg(windows)]
            job,
        });
        self.commands.lock().insert(id.clone(), active.clone());
        if invocation.timeout > 0 {
            let _ = active.deadline.send(Some(
                tokio::time::Instant::now() + Duration::from_millis(invocation.timeout),
            ));
        }

        let out = std::sync::Arc::new(Mutex::new(
            std::fs::File::create(&file).map_err(|e| e.to_string())?,
        ));
        let output_task = capture_output(reader, active.clone(), out);

        let service = Arc::downgrade(self);
        let manager_active = active.clone();
        tokio::spawn(async move {
            let active = manager_active;
            let status = wait_for_exit(child, &active, deadline_rx, stop_rx).await;
            active.end(ShellStatus::Exited);
            let _ = output_task.await;
            let snapshot = record_exit(&active, status);
            if snapshot.status == ShellStatus::Running {
                return;
            }
            active.done.send_if_modified(|done| {
                if done.is_none() {
                    *done = Some(Ok(snapshot.clone()));
                    true
                } else {
                    false
                }
            });
            let Some(service) = service.upgrade() else {
                return;
            };
            announce_exit(&service, &snapshot);
        });
        self.emit(ShellEvent::Created {
            info: Box::new(info.clone()),
            location: None,
        });
        Ok(info)
    }
}

/// Starts the shell with a cleared environment, returning it and the read end of its shared output pipe.
fn start_process(
    invocation: &ShellInvocation,
) -> Result<(tokio::process::Child, std::io::PipeReader), String> {
    let args = crate::shell::select::args(&invocation.shell, &invocation.command);
    let mut command = tokio::process::Command::new(&invocation.shell);
    command
        .args(&args)
        .current_dir(&invocation.cwd)
        .env_clear()
        .envs(&invocation.env)
        .stdin(Stdio::null());
    // stdout and stderr share one pipe, so the output keeps the order the command wrote it in (two pipes read
    // by two tasks could swap chunks written back to back, like `echo out; echo err >&2`).
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let stderr_writer = writer.try_clone().map_err(|e| e.to_string())?;
    command
        .stdout(Stdio::from(writer))
        .stderr(Stdio::from(stderr_writer));
    #[cfg(unix)]
    command.process_group(0);
    let spawned = command.spawn();
    // Close this process's copies of the write end, so the reader sees the end once the command (and anything
    // it left running with the pipe) is gone.
    drop(command);
    let child = spawned.map_err(|e| e.to_string())?;
    Ok((child, reader))
}

/// Copies the command's output to its file, tracking size and line starts on `active`.
fn capture_output(
    reader: std::io::PipeReader,
    active: Arc<Active>,
    out: Arc<Mutex<std::fs::File>>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut reader = reader;
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = &buffer[..n];
                    let mut file = out.lock();
                    let _ = file.write_all(chunk);
                    let size = active.size.load(Ordering::SeqCst);
                    let mut newline_count = 0;
                    let mut last_starts = [None, None];
                    for (index, byte) in chunk.iter().enumerate() {
                        if *byte == b'\n' {
                            newline_count += 1;
                            last_starts = [last_starts[1], Some(size + index as u64 + 1)];
                        }
                    }
                    if newline_count > 0 {
                        active
                            .newlines
                            .fetch_add(newline_count as u64, Ordering::SeqCst);
                        if let Some(latest) = last_starts[1] {
                            let mut line_starts = active.line_starts.lock();
                            let previous = if newline_count > 1 {
                                last_starts[0].unwrap_or(line_starts[1])
                            } else {
                                line_starts[1]
                            };
                            *line_starts = [previous, latest];
                        }
                    }
                    active.size.store(size + n as u64, Ordering::SeqCst);
                }
            }
        }
        let _ = out.lock().flush();
    })
}

/// Waits for the process to exit.
///
/// The process exit, the timeout and a stop race to record how the command ended (`Active::end`); the
/// first wins. A stop (a timeout is one) keeps its status but still records how the killed process exited.
/// The terminal status is applied only once captured output is complete (3bdab634e).
async fn wait_for_exit(
    mut child: tokio::process::Child,
    active: &Arc<Active>,
    mut deadline_rx: watch::Receiver<Option<tokio::time::Instant>>,
    mut stop_rx: watch::Receiver<Option<ShellStatus>>,
) -> Option<std::process::ExitStatus> {
    loop {
        let deadline = *deadline_rx.borrow();
        tokio::select! {
            status = child.wait() => break status.ok(),
            _ = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                // Timeout: record it (unless a stop already did), kill the process group, keep waiting for
                // exit.
                active.end(ShellStatus::Timeout);
                kill_tree(active);
                let _ = active.deadline.send(None);
                let status = child.wait().await.ok();
                break status;
            }
            changed = stop_rx.changed() => {
                let reason = *stop_rx.borrow();
                // `stop` recorded it; a recorded stop always kills.
                if let (Ok(()), Some(_)) = (changed, reason) {
                    kill_tree(active);
                    let _ = active.deadline.send(None);
                    break child.wait().await.ok();
                }
            }
            changed = deadline_rx.changed() => {
                if changed.is_err() {
                    break child.wait().await.ok();
                }
            }
        }
    }
}

/// Applies the process's exit to the command's info, once, and returns the resulting snapshot.
fn record_exit(active: &Active, status: Option<std::process::ExitStatus>) -> ShellInfo {
    let mut info = active.info.lock();
    if info.status == ShellStatus::Running {
        // A timeout keeps its status and time but still records how the killed process exited.
        let (ended, completed) = active
            .ended
            .lock()
            .unwrap_or((ShellStatus::Exited, crate::util::now_ms()));
        (info.status, info.time.completed) = (ended, Some(completed));
        if let Some(status) = status {
            match status.code() {
                Some(code) => info.exit = Some(code as i64),
                None => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        info.signal = status.signal().map(signal_name);
                    }
                }
            }
        }
    }
    info.clone()
}

/// Emits the exit event for a still-tracked command and evicts the oldest exited commands past the limit.
fn announce_exit(service: &Arc<ShellService>, snapshot: &ShellInfo) {
    if !service.commands.lock().contains_key(&snapshot.id) {
        return;
    }
    service.emit(ShellEvent::Exited {
        id: snapshot.id.clone(),
        exit: snapshot.exit,
        status: snapshot.status,
        location: None,
    });
    let evict: Vec<String> = {
        let mut order = service.exit_order.lock();
        order.push(snapshot.id.clone());
        let excess = order.len().saturating_sub(EXITED_LIMIT);
        order.iter().take(excess).cloned().collect()
    };
    for old in evict {
        service.remove_command(&old);
    }
}
