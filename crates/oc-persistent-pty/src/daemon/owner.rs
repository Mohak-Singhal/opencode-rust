//! The long-lived owner connection and its actor.

use std::sync::Weak;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::frame::{FrameReader, encode_envelope};
use crate::wire::{Registration, WireResponse};

use super::{State, Stream, TIMEOUT, connect_socket};

pub(super) struct OwnerCall {
    pub(super) request: Value,
    pub(super) reply: oneshot::Sender<Result<WireResponse, String>>,
}

pub(super) struct Owner {
    pub(super) seq: u64,
    pub(super) tx: mpsc::Sender<OwnerCall>,
}

type OwnerReader = FrameReader<tokio::io::ReadHalf<Stream>>;

type OwnerWriter = tokio::io::WriteHalf<Stream>;

pub(super) async fn exchange<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut FrameReader<R>,
    writer: &mut W,
    token: &str,
    request: &Value,
) -> Result<WireResponse, String> {
    let payload = encode_envelope(token, request)?;
    writer
        .write_all(&payload)
        .await
        .map_err(|e| e.to_string())?;
    let frame = reader
        .next()
        .await?
        .ok_or_else(|| "PTY daemon closed its ownership connection".to_string())?;
    let response = WireResponse::decode(&frame)?;
    if let WireResponse::Error { message } = response {
        return Err(message);
    }
    Ok(response)
}

/// `openOwner`: connect and claim ownership (`own`).
pub(super) async fn open_owner(
    registration: &Registration,
    ticket: Option<&str>,
) -> Result<(OwnerReader, OwnerWriter), String> {
    let stream = connect_socket(&registration.socket)
        .await
        .map_err(|e| e.to_string())?;
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = FrameReader::new(read);
    let mut request = json!({ "op": "own", "instance_id": registration.instance_id });
    if let Some(ticket) = ticket {
        request["ticket"] = Value::String(ticket.to_string());
    }
    let response = exchange(&mut reader, &mut write, &registration.token, &request).await?;
    if response != WireResponse::Owned {
        return Err("PTY daemon does not support server ownership".into());
    }
    Ok((reader, write))
}

/// Owns the owner socket: serializes exchanges and notices when the daemon closes it.
pub(super) async fn owner_actor(
    state: Weak<Mutex<State>>,
    seq: u64,
    token: String,
    mut reader: OwnerReader,
    mut writer: OwnerWriter,
    mut calls: mpsc::Receiver<OwnerCall>,
) {
    loop {
        tokio::select! {
            call = calls.recv() => {
                let Some(call) = call else { break };
                match tokio::time::timeout(TIMEOUT, exchange(&mut reader, &mut writer, &token, &call.request)).await {
                    Ok(result) => {
                        let _ = call.reply.send(result);
                    }
                    Err(_) => {
                        let _ = call.reply.send(Err("PTY handoff preparation timed out".into()));
                        break;
                    }
                }
            }
            frame = reader.next() => {
                // The daemon never writes unsolicited frames; EOF/error means the connection is gone.
                if !matches!(frame, Ok(Some(_))) {
                    break;
                }
            }
        }
    }
    drop(writer);
    drop(reader);
    if let Some(state) = state.upgrade() {
        let mut state = state.lock();
        if state.owner.as_ref().is_some_and(|owner| owner.seq == seq) {
            state.owner = None;
            state.registration = None;
        }
    }
}
