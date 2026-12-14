//! Subscription connections: parameters and the raw subscribe and wait exchanges.

use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::frame::{FrameReader, encode_envelope};
use crate::wire::{Exited, Registration, Role, WireResponse, decode_base64};

use super::{
    DaemonAttachment, DaemonError, DetachHandle, ErrorKind, Replay, connect_socket, error_kind,
    failure,
};

/// Subscription parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscribeInput {
    pub cursor: u64,
    pub attachment_id: String,
    pub role: Role,
    pub takeover: bool,
}

/// `subscribePromise`.
pub(super) async fn subscribe_raw(
    registration: &Registration,
    terminal: u64,
    input: &SubscribeInput,
) -> Result<DaemonAttachment, DaemonError> {
    let connect = |message: String| DaemonError::new(ErrorKind::Connect, message);
    let mut stream = connect_socket(&registration.socket)
        .await
        .map_err(|e| connect(e.to_string()))?;
    let payload = encode_envelope(
        &registration.token,
        &json!({
            "op": "subscribe",
            "id": terminal,
            "offset": input.cursor,
            "attachment_id": input.attachment_id,
            "role": input.role.as_str(),
            "takeover": input.takeover,
        }),
    )
    .map_err(connect)?;
    stream
        .write_all(&payload)
        .await
        .map_err(|e| connect(e.to_string()))?;
    let mut reader = FrameReader::new(stream);
    let initial = reader
        .next()
        .await
        .map_err(connect)?
        .ok_or_else(|| connect("opencode-pty closed before attachment".into()))?;
    let response = WireResponse::decode(&initial).map_err(connect)?;
    match response {
        WireResponse::Error { message } => Err(DaemonError::new(error_kind(&message), message)),
        WireResponse::Attached {
            process: terminal,
            role,
            generation,
            requested_offset,
            available_offset,
            end_offset,
            truncated,
            replay_base64,
        } => Ok(DaemonAttachment {
            terminal,
            role,
            generation,
            replay: Replay {
                requested_offset,
                available_offset,
                end_offset,
                truncated,
                data: decode_base64(&replay_base64),
            },
            reader: Some(reader),
            handle: DetachHandle::default(),
        }),
        other => Err(connect(format!(
            "unexpected opencode-pty response: {}",
            other.type_name()
        ))),
    }
}

/// `waitPromise`: `{op:"wait", id}` on a connection of its own, answered once the process exited.
pub(super) async fn wait_raw(
    registration: &Registration,
    process: u64,
) -> Result<Exited, DaemonError> {
    let connect = |message: String| DaemonError::new(ErrorKind::Connect, message);
    let mut stream = connect_socket(&registration.socket)
        .await
        .map_err(|e| connect(e.to_string()))?;
    let payload = encode_envelope(&registration.token, &json!({ "op": "wait", "id": process }))
        .map_err(failure(ErrorKind::Protocol))?;
    stream
        .write_all(&payload)
        .await
        .map_err(|e| connect(e.to_string()))?;
    let mut reader = FrameReader::new(stream);
    // The connection was open, so a missing reply means the daemon went away while the process ran.
    let frame = match reader.next().await {
        Ok(Some(frame)) => frame,
        Ok(None) | Err(_) => {
            return Err(connect(
                "opencode-pty closed before the process exited".into(),
            ));
        }
    };
    match WireResponse::decode(&frame).map_err(failure(ErrorKind::Response))? {
        WireResponse::Error { message } => Err(DaemonError::new(error_kind(&message), message)),
        WireResponse::Exited {
            exit_code,
            signal,
            final_offset,
            output_lines,
            output_error,
            exited_at,
        } => Ok(Exited {
            exit_code,
            signal,
            final_offset,
            output_lines,
            output_error,
            exited_at,
        }),
        other => Err(DaemonError::new(
            ErrorKind::Response,
            format!("unexpected opencode-pty response: {}", other.type_name()),
        )),
    }
}
