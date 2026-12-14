//! The open `WebSocketConnection`, its connector trait and the direct connector.

use super::error::{WsError, transport_error};
use super::queue::MessageStream;
use super::{client, open};
use crate::error::{AIError, ErrorKind, TransportOperation};
use crate::route::Headers;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

pub(super) type Sink = client::Writer;

/// An open WebSocket (`WebSocketConnection`): text sends, the inbound message queue and close.
pub struct WebSocketConnection {
    pub(super) url: String,
    pub(super) sink: Arc<tokio::sync::Mutex<Option<Sink>>>,
    pub(super) messages: parking_lot::Mutex<Option<MessageStream>>,
    pub(super) reader: tokio::task::AbortHandle,
    pub(super) closed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) deflate: Option<client::DeflateParams>,
}

impl WebSocketConnection {
    /// `sendText`.
    pub async fn send_text(&self, message: String) -> Result<(), AIError> {
        let not_open = |state: u8| {
            transport_error(
                format!("WebSocket is not open (state {state})"),
                TransportOperation::Write,
                WsError {
                    url: Some(&self.url),
                    phase: Some("send"),
                    delivery: Some("not-sent"),
                    ..Default::default()
                },
            )
        };
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(not_open(3));
        }
        let mut sink = self.sink.lock().await;
        let Some(sink) = sink.as_mut() else {
            return Err(not_open(3));
        };
        sink.text(&message).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::NotConnected => not_open(3),
            _ => transport_error(
                e.to_string(),
                TransportOperation::Write,
                WsError {
                    url: Some(&self.url),
                    phase: Some("send"),
                    delivery: Some("not-sent"),
                    ..Default::default()
                },
            ),
        })
    }

    /// The inbound messages (taken once). Ends with an error when the socket closes or fails.
    pub fn take_messages(&self) -> Option<MessageStream> {
        self.messages.lock().take()
    }

    /// `close`: stop reading and send a normal close (1000) unless the socket is already closed. The
    /// close frame goes out in the background.
    pub fn close(&self) {
        if let Some(close) = self.begin_close()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(close);
        }
    }

    /// [`close`](Self::close), waiting until the close frame was sent (shutdown).
    pub async fn close_and_wait(&self) {
        if let Some(close) = self.begin_close() {
            close.await;
        }
    }

    fn begin_close(&self) -> Option<impl std::future::Future<Output = ()> + Send + 'static> {
        if self.closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        self.reader.abort();
        let sink = self.sink.clone();
        Some(async move {
            let mut guard = sink.lock().await;
            if let Some(mut sink) = guard.take() {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    let _ = sink.control(client::OP_CLOSE, &1000u16.to_be_bytes()).await;
                    let _ = sink.io.shutdown().await;
                })
                .await;
            }
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The negotiated `permessage-deflate` parameters (`None`: the server accepted no extension).
    pub fn deflate(&self) -> Option<client::DeflateParams> {
        self.deflate
    }
}

impl Drop for WebSocketConnection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// `WebSocketConnector`.
#[async_trait::async_trait]
pub trait WebSocketConnector: Send + Sync {
    async fn open(&self, url: &str, headers: &Headers) -> Result<WebSocketConnection, AIError>;
}

/// The default connector (`WebSocketTransport.open` with the platform constructor).
#[derive(Debug, Clone, Copy, Default)]
pub struct DirectConnector;

#[async_trait::async_trait]
impl WebSocketConnector for DirectConnector {
    async fn open(&self, url: &str, headers: &Headers) -> Result<WebSocketConnection, AIError> {
        open(url, headers).await
    }
}
