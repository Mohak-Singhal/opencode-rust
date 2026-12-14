//! The socket reader task: frame parsing, ping answers and message forwarding.

use super::connection::Sink;
use super::error::{WsError, transport_error};
use super::queue::{ByteBudget, WsMessage};
use super::{MAX_FRAME_BYTES, client};
use crate::error::{AIError, TransportOperation};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// State the reader task owns besides the socket and frame parser.
pub(super) struct ReaderCtx {
    pub(super) read_url: String,
    pub(super) message_url: String,
    pub(super) read_closed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) read_sink: Arc<tokio::sync::Mutex<Option<Sink>>>,
    pub(super) read_budget: Arc<ByteBudget>,
    pub(super) tx: mpsc::Sender<Result<WsMessage, AIError>>,
}

/// Reader task: parses inbound frames, answers pings, and forwards messages until the socket ends.
pub(super) async fn read_loop(
    ctx: ReaderCtx,
    mut source: tokio::io::ReadHalf<client::BoxIo>,
    mut frames: client::Reader,
) {
    let ReaderCtx {
        read_url,
        message_url,
        read_closed,
        read_sink,
        read_budget,
        tx,
    } = ctx;
    let close_error = |code: u16, reason: String| {
        transport_error(
            format!("WebSocket closed with code {code}"),
            TransportOperation::Read,
            WsError {
                url: Some(&read_url),
                code: Some(&code.to_string()),
                phase: Some("close"),
                body: Some(reason),
                ..Default::default()
            },
        )
    };
    // Ends the socket from this side: a close frame (when there is one to send), then the write half.
    let finish = |close: Option<(u16, String)>| {
        read_closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let sink = read_sink.clone();
        async move {
            if let Some(mut sink) = sink.lock().await.take() {
                if let Some((code, reason)) = close {
                    let mut payload = code.to_be_bytes().to_vec();
                    payload.extend_from_slice(reason.as_bytes());
                    let _ = sink.control(client::OP_CLOSE, &payload).await;
                }
                let _ = sink.io.shutdown().await;
            }
        }
    };
    let too_large = |body: String| {
        transport_error(
            "WebSocket message exceeds the 16 MiB limit",
            TransportOperation::Read,
            WsError {
                url: Some(&read_url),
                code: Some("message-too-large"),
                phase: Some("receive"),
                body: Some(body),
                ..Default::default()
            },
        )
    };
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let message =
            match frames.next_message() {
                Ok(Some(message)) => message,
                Ok(None) => {
                    match source.read(&mut chunk).await {
                        Ok(n) if n > 0 => frames.buf.extend_from_slice(&chunk[..n]),
                        // The peer went away without a close frame: the runtime reports an abnormal closure
                        // (Bun 1.4.4, which 2.1 runs on, gives it an empty reason; 1.4.2 said "Connection ended").
                        _ => {
                            finish(None).await;
                            read_budget.reserve(1).await;
                            let _ = tx.send(Err(close_error(1006, String::new()))).await;
                            return;
                        }
                    }
                    continue;
                }
                // A protocol violation fails the socket: the runtime's error event comes first.
                Err(error) => {
                    finish(error.close_code.map(|code| (code, String::new()))).await;
                    read_budget.reserve(1).await;
                    let _ = tx.send(Err(transport_error(
                        format!(
                            "WebSocket error: WebSocket connection to '{message_url}' failed: {}",
                            error.message
                        ),
                        TransportOperation::Read,
                        WsError {
                            url: Some(&read_url),
                            code: Some("message"),
                            phase: Some("receive"),
                            ..Default::default()
                        },
                    ))).await;
                    return;
                }
            };
        match message {
            client::Inbound::Text(text) => {
                // `rejectOversized`: the frame is refused and the socket closed with 1009.
                if text.len() > MAX_FRAME_BYTES {
                    finish(Some((1009, "Message too large".into()))).await;
                    read_budget.reserve(1).await;
                    let _ = tx.send(Err(too_large(text))).await;
                    return;
                }
                let n = text.len();
                read_budget.reserve(n).await;
                if tx.send(Ok(WsMessage::Text(text))).await.is_err() {
                    read_budget.release(n);
                    return;
                }
            }
            client::Inbound::Binary(bytes) => {
                if bytes.len() > MAX_FRAME_BYTES {
                    finish(Some((1009, "Message too large".into()))).await;
                    read_budget.reserve(1).await;
                    let _ = tx
                        .send(Err(too_large(String::from_utf8_lossy(&bytes).into_owned())))
                        .await;
                    return;
                }
                let n = bytes.len();
                read_budget.reserve(n).await;
                if tx.send(Ok(WsMessage::Binary(bytes))).await.is_err() {
                    read_budget.release(n);
                    return;
                }
            }
            client::Inbound::Ping(payload) => {
                if let Some(sink) = read_sink.lock().await.as_mut() {
                    let _ = sink.control(client::OP_PONG, &payload).await;
                }
            }
            client::Inbound::Close(code, reason) => {
                finish(Some((
                    if code == 1005 { 1000 } else { code },
                    String::new(),
                )))
                .await;
                read_budget.reserve(1).await;
                let _ = tx.send(Err(close_error(code, reason))).await;
                return;
            }
        }
    }
}
