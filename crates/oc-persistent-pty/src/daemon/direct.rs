//! Registration discovery and one-shot requests that do not need a transport.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::frame::{FrameReader, encode_envelope};
use crate::wire::{Registration, WireResponse};

use super::{DaemonError, ErrorKind, TIMEOUT, connect_socket, error_kind, exchange, failure};

pub(super) fn terminate(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: plain kill(2) on our own child's pid.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        return;
    }
    let _ = child.start_kill();
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) async fn discover_in(directory: &Path) -> Result<Registration, DaemonError> {
    let text = tokio::fs::read_to_string(directory.join("service.json"))
        .await
        .map_err(|e| DaemonError::new(ErrorKind::Connect, e.to_string()))?;
    let decoded: Registration = serde_json::from_str(&text)
        .map_err(|e| DaemonError::new(ErrorKind::Protocol, e.to_string()))?;
    if decoded.protocol != crate::frame::PROTOCOL_VERSION {
        return Err(DaemonError {
            kind: ErrorKind::Protocol,
            message: format!(
                "opencode-pty protocol mismatch: daemon={}, client={}",
                decoded.protocol,
                crate::frame::PROTOCOL_VERSION
            ),
            pid: Some(decoded.pid),
        });
    }
    let response = one_shot(&decoded, json!({ "op": "ping" })).await?;
    match response {
        WireResponse::Pong {
            instance_id,
            pid,
            protocol,
            ..
        } if instance_id == decoded.instance_id
            && pid == decoded.pid
            && protocol == crate::frame::PROTOCOL_VERSION =>
        {
            Ok(decoded)
        }
        _ => Err(DaemonError::new(
            ErrorKind::Protocol,
            "opencode-pty registration mismatch",
        )),
    }
}

/// `oneShot(registration, request)`: a fresh connection per request, 5 s overall timeout.
pub(crate) async fn one_shot(
    registration: &Registration,
    request: Value,
) -> Result<WireResponse, DaemonError> {
    let payload =
        encode_envelope(&registration.token, &request).map_err(failure(ErrorKind::Protocol))?;
    let dispatched = AtomicBool::new(false);
    let exchange = async {
        let mut stream = connect_socket(&registration.socket)
            .await
            .map_err(|e| DaemonError::new(ErrorKind::Connect, e.to_string()))?;
        dispatched.store(true, Ordering::Release);
        stream
            .write_all(&payload)
            .await
            .map_err(|e| DaemonError::new(ErrorKind::Response, e.to_string()))?;
        let mut reader = FrameReader::new(&mut stream);
        let frame = reader
            .next()
            .await
            .map_err(failure(ErrorKind::Response))?
            .ok_or_else(|| {
                DaemonError::new(ErrorKind::Response, "opencode-pty closed without response")
            })?;
        let response = WireResponse::decode(&frame).map_err(failure(ErrorKind::Response))?;
        if let WireResponse::Error { message } = response {
            return Err(DaemonError::new(error_kind(&message), message));
        }
        Ok(response)
    };
    match tokio::time::timeout(TIMEOUT, exchange).await {
        Ok(result) => result,
        Err(_) => Err(DaemonError::new(
            if dispatched.load(Ordering::Acquire) {
                ErrorKind::Response
            } else {
                ErrorKind::Connect
            },
            "opencode-pty request timed out",
        )),
    }
}
