//! Client for opencode's persistent terminals (`packages/core/src/persistent-pty/**`).
//!
//! Terminals and pipe processes (shell commands) live in the external `opencode-pty` daemon
//! (npm `@opencode/pty@0.6.0`, protocol 9) so they survive server restarts. [`PersistentPty`] is
//! the service the HTTP `persistentPty.*` endpoints, the TUI terminal pane and the shell service
//! use; see `README.md`.

pub mod binary;
pub mod daemon;
pub mod frame;
pub mod handoff;
mod pipe;
#[cfg(all(unix, feature = "testing"))]
pub mod testing;
pub mod types;
pub mod wire;
pub mod ws;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

pub use binary::{AVAILABLE, BinaryResolver, available};
pub use daemon::{
    BinaryFn, DaemonError, DaemonTransport, DetachHandle, ErrorKind, Replay, SubscribeInput,
};
pub use handoff::Handoff;
pub use pipe::{CreatePipeInput, PipeError, PipeExit, PipeInfo, PipeLifecycle, Signal};
pub use types::{
    BusEvent, CreateInput, Cursor, Info, Output, ReadResult, Screen, Size, Snapshot, Status,
    UpdateInput, from_id, to_id,
};
pub use wire::{Exited, Lifecycle, ProcessInfo, Role, StreamEvent};

/// Metadata a client stores with a pipe process (`Metadata`).
pub type Metadata = serde_json::Map<String, Value>;

/// Service errors (`PersistentPty.UnavailableError` / `PersistentPty.NotFoundError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Maps to HTTP `ServiceUnavailableError {message, service: "opencode-pty"}`.
    #[error("{0}")]
    Unavailable(String),
    /// Maps to HTTP `PtyNotFoundError {ptyID, message: "PTY session not found: <id>"}`.
    #[error("PTY session not found: {0}")]
    NotFound(String),
    /// `PersistentPty.InvalidCwdError`: maps to HTTP 400 `InvalidRequestError` (`kind: "invalid_cwd"`).
    #[error("{message}")]
    InvalidCwd { cwd: String, message: String },
}

/// Node `path.resolve(input)`: joined onto the process cwd when relative, then normalized
/// lexically (no symlinks resolved).
fn resolve_path(input: &str) -> String {
    let path = std::path::Path::new(input);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("/"))
            .join(path)
    };
    let mut out = std::path::PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl From<DaemonError> for Error {
    fn from(error: DaemonError) -> Self {
        Error::Unavailable(error.message)
    }
}

fn unexpected(response: &wire::WireResponse) -> Error {
    Error::Unavailable(format!(
        "unexpected opencode-pty response: {}",
        response.type_name()
    ))
}

/// Default program for new terminals (`ShellSelect.environment(global.bin)`).
pub type ShellFn = Arc<dyn Fn() -> String + Send + Sync>;

/// `PersistentPty.Options` plus Rust-side injection points.
#[derive(Clone, Default)]
pub struct Options {
    /// Inherited restart handoff (see [`handoff::take_from_env`]).
    pub handoff: Option<Handoff>,
    /// Parent of per-server daemon runtime directories; defaults to `<state>/pty`.
    pub root: Option<PathBuf>,
    /// Override the binary resolver (default: [`BinaryResolver`] over `global.bin`).
    pub binary: Option<BinaryFn>,
    /// Override the default shell (default: [`shell_environment`]).
    pub shell: Option<ShellFn>,
    /// HTTP client for the npm download (default: a new client).
    pub http: Option<reqwest::Client>,
    /// Initial daemon name (default: random UUID).
    pub id: Option<String>,
}

struct Inner {
    daemon: DaemonTransport,
    events: broadcast::Sender<BusEvent>,
    /// Controller activity selects a terminal; observer reads and pane visibility do not.
    current: Mutex<HashMap<String, String>>,
    removing: Mutex<HashSet<String>>,
    shell: ShellFn,
    /// When the prepared handoff's ticket expires (ms); 0 when none is prepared.
    handoff_expires_at: AtomicI64,
    /// The resolver behind the default binary; `None` when the binary was injected.
    resolver: Option<BinaryResolver>,
    /// Set once the binary was found without a download.
    installed: std::sync::OnceLock<()>,
    prefetching: std::sync::atomic::AtomicBool,
}

/// The persistent PTY service (`PersistentPty.Service`). Cheap to clone.
#[derive(Clone)]
pub struct PersistentPty {
    inner: Arc<Inner>,
}

/// `parseID`: the daemon id of one of our terminal IDs.
fn parse_id(value: &str) -> Option<u64> {
    from_id(value).ok()
}

mod attachment;
mod service;
mod shell;
mod terminal_io;
mod terminals;

pub use self::attachment::{AttachInput, Attachment, EventStream};
pub use self::shell::shell_environment;
