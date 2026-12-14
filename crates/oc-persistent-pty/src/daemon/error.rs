//! Daemon error kinds and constructors.

use crate::wire::Registration;

/// `DaemonError.kind`. `Connect`, `Spawn`, `Registration` and `Protocol` mean the daemon could not be reached or
/// started and the request never ran; `Response` means the request was sent but its reply was lost; `Request` is
/// the daemon's own `error` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Connect,
    Response,
    Registration,
    Protocol,
    Spawn,
    Request,
}

/// `PersistentPty.DaemonError`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct DaemonError {
    pub kind: ErrorKind,
    pub message: String,
    pub pid: Option<u64>,
}

impl DaemonError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            pid: None,
        }
    }
}

pub(super) fn failure(kind: ErrorKind) -> impl Fn(String) -> DaemonError {
    move |message| DaemonError::new(kind, message)
}

/// `responseError`: the daemon's own `error` reply.
pub(super) fn error_kind(message: &str) -> ErrorKind {
    if message == "authentication failed" {
        ErrorKind::Registration
    } else {
        ErrorKind::Request
    }
}
