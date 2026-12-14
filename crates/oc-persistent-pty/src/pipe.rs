//! Pipe processes: non-PTY commands the daemon runs with output written to a file
//! (`createPipe` / `waitPipe` / `listPipes` ...), their types and errors.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::daemon::{DaemonError, ErrorKind};
use crate::wire::{self, Exited, Lifecycle, ProcessInfo};
use crate::{Metadata, PersistentPty};

/// Errors of the pipe-process methods.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PipeError {
    /// `PersistentPty.UnavailableError`: the daemon could not be reached or started; the request never ran, so
    /// running the command some other way is safe.
    #[error("{0}")]
    Unavailable(String),
    /// `PersistentPty.RequestError`: the daemon rejected the request, or its reply was lost after it was sent, so
    /// it may have run.
    #[error("{0}")]
    Request(String),
    /// `PersistentPty.ProcessNotFoundError`: an unknown id, a terminal, or no daemon running.
    #[error("opencode-pty process {0} not found")]
    NotFound(u64),
}

/// Only a failure before the request was sent is safe to retry somewhere else (`pipeError`).
fn pipe_error(error: DaemonError) -> PipeError {
    match error.kind {
        ErrorKind::Request | ErrorKind::Response => PipeError::Request(error.message),
        _ => PipeError::Unavailable(error.message),
    }
}

fn unexpected_pipe(response: &wire::WireResponse) -> PipeError {
    PipeError::Request(format!(
        "unexpected opencode-pty response: {}",
        response.type_name()
    ))
}

/// A signal for a pipe process (`Signal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Term,
    Int,
    Kill,
}

impl Signal {
    pub fn as_str(self) -> &'static str {
        match self {
            Signal::Term => "SIGTERM",
            Signal::Int => "SIGINT",
            Signal::Kill => "SIGKILL",
        }
    }
}

/// How a pipe process stands (`PipeInfo.lifecycle`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeLifecycle {
    Running,
    Exited {
        exit_code: Option<u64>,
        signal: Option<String>,
    },
    Failed {
        message: String,
    },
}

/// A non-PTY process run by the daemon, its output written to `output_path` (`PipeInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeInfo {
    pub id: u64,
    pub pid: Option<u64>,
    pub command: Vec<String>,
    pub cwd: String,
    pub group_id: String,
    pub lifecycle: PipeLifecycle,
    /// Bytes counted so far; the file can hold a little more. Pair only bytes up to here with `output_lines`.
    pub output_tail: u64,
    pub output_lines: u64,
    pub output_path: String,
    pub output_error: Option<String>,
    pub metadata: Metadata,
    pub started_at: u64,
    pub exited_at: Option<u64>,
}

impl PipeInfo {
    /// `toPipeInfo`; `None` for a terminal.
    pub fn from_wire(value: &ProcessInfo) -> Option<Self> {
        let pipe = value.pipe.as_ref()?;
        Some(PipeInfo {
            id: value.id,
            pid: value.pid,
            command: value.command.clone(),
            cwd: value.cwd.clone(),
            group_id: value.group_id.clone(),
            lifecycle: match &value.lifecycle {
                Lifecycle::Running => PipeLifecycle::Running,
                Lifecycle::Exited { exit_code, signal } => PipeLifecycle::Exited {
                    exit_code: *exit_code,
                    signal: signal.clone(),
                },
                Lifecycle::Failed { message } => PipeLifecycle::Failed {
                    message: message.clone(),
                },
            },
            output_tail: value.output_tail,
            output_lines: pipe.output_lines,
            output_path: pipe.output_path.clone(),
            output_error: pipe.output_error.clone(),
            metadata: pipe.metadata.clone(),
            started_at: value.started_at,
            exited_at: value.exited_at,
        })
    }
}

/// How a pipe process ended (`PipeExit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeExit {
    pub exit_code: Option<u64>,
    pub signal: Option<String>,
    /// Runs past the file's size when `output_error` is set; use the file's real size instead.
    pub final_offset: u64,
    pub output_lines: u64,
    pub output_error: Option<String>,
    pub exited_at: u64,
}

impl From<Exited> for PipeExit {
    fn from(value: Exited) -> Self {
        PipeExit {
            exit_code: value.exit_code,
            signal: value.signal,
            final_offset: value.final_offset,
            output_lines: value.output_lines.unwrap_or(0),
            output_error: value.output_error,
            exited_at: value.exited_at,
        }
    }
}

/// `CreatePipeInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePipeInput {
    pub program: String,
    pub args: Vec<String>,
    /// Absolute.
    pub cwd: String,
    /// The child's whole environment; the daemon's own is not inherited.
    pub env: HashMap<String, String>,
    pub group_id: String,
    /// Absolute; truncated on open, symlinks refused.
    pub output_path: String,
    pub metadata: Metadata,
}

impl PersistentPty {
    /// `createPipe(input)`: starts the daemon if needed. Fall back to another spawner only on
    /// [`PipeError::Unavailable`].
    pub async fn create_pipe(
        &self,
        input: CreatePipeInput,
    ) -> std::result::Result<PipeInfo, PipeError> {
        let response = self
            .inner
            .daemon
            .request(
                json!({
                    "op": "create_pipe",
                    "program": input.program,
                    "args": input.args,
                    "cwd": input.cwd,
                    "env": input.env,
                    "group_id": input.group_id,
                    "output_path": input.output_path,
                    "metadata": input.metadata,
                }),
                true,
            )
            .await
            .map_err(pipe_error)?;
        match &response {
            wire::WireResponse::Created { process } => {
                PipeInfo::from_wire(process).ok_or_else(|| unexpected_pipe(&response))
            }
            _ => Err(unexpected_pipe(&response)),
        }
    }

    /// `waitPipe(id)`: resolves when the process exits, on its own connection with no timeout; dropping the future
    /// closes it.
    pub async fn wait_pipe(&self, id: u64) -> std::result::Result<PipeExit, PipeError> {
        self.inner
            .daemon
            .wait(id)
            .await
            .map(PipeExit::from)
            .map_err(pipe_error)
    }

    /// `getPipe(id)`: [`PipeError::NotFound`] for an unknown id, a terminal, or when no daemon is running.
    pub async fn get_pipe(&self, id: u64) -> std::result::Result<PipeInfo, PipeError> {
        let found = self
            .lookup(id)
            .await
            .map_err(|error| PipeError::Unavailable(error.message))?;
        found
            .as_ref()
            .and_then(PipeInfo::from_wire)
            .ok_or(PipeError::NotFound(id))
    }

    async fn pipe_command(&self, value: Value) -> std::result::Result<(), PipeError> {
        let response = self
            .inner
            .daemon
            .request(value, false)
            .await
            .map_err(pipe_error)?;
        if response == wire::WireResponse::Ok {
            Ok(())
        } else {
            Err(unexpected_pipe(&response))
        }
    }

    /// `signalPipe(id, signal)`: signals the process group without forgetting the process; `wait_pipe` then reports
    /// the signal.
    pub async fn signal_pipe(&self, id: u64, signal: Signal) -> std::result::Result<(), PipeError> {
        self.pipe_command(json!({ "op": "signal", "id": id, "signal": signal.as_str() }))
            .await
    }

    /// `setPipeMetadata(id, metadata)`: replaces the stored metadata.
    pub async fn set_pipe_metadata(
        &self,
        id: u64,
        metadata: Metadata,
    ) -> std::result::Result<(), PipeError> {
        self.pipe_command(json!({ "op": "set_metadata", "id": id, "metadata": metadata }))
            .await
    }

    /// `terminatePipe(id)`: kills the process if it still runs and forgets it; the output file is left alone.
    pub async fn terminate_pipe(&self, id: u64) -> std::result::Result<(), PipeError> {
        self.pipe_command(json!({ "op": "terminate", "id": id }))
            .await
    }

    /// `listPipes()`: never starts the daemon; empty when none is running.
    pub async fn list_pipes(&self) -> std::result::Result<Vec<PipeInfo>, PipeError> {
        let response = self
            .inner
            .daemon
            .request_if_running(json!({ "op": "list", "mode": "pipe" }))
            .await
            .map_err(pipe_error)?;
        match response {
            None => Ok(Vec::new()),
            Some(wire::WireResponse::Processes { processes }) => {
                Ok(processes.iter().filter_map(PipeInfo::from_wire).collect())
            }
            Some(other) => Err(unexpected_pipe(&other)),
        }
    }
}
