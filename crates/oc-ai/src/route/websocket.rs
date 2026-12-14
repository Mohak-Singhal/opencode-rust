//! WebSocket channel transport (`route/transport/websocket-channel.ts`, `route/transport/websocket.ts`).
//!
//! A route with a WebSocket channel (the Open Responses channel transport) hands a
//! [`ChannelExchange`] to the caller's [`ChannelExecutor`] (core's `SessionModelTransport`), which owns
//! the socket: it sends the driver's `response.create` message, feeds every inbound text frame through
//! the driver and returns the frames the route parses like SSE data. The exchange carries an HTTP
//! fallback for executors that decide not to use the socket.
//!
//! [`open`] is the socket upstream's runtime opens (`core/src/effect/websocket-constructor.ts` on Bun
//! 1.4.4): through the proxy the environment selects ([`proxy`]), with Bun's upgrade request and
//! `permessage-deflate` ([`client`]).

use crate::error::AIError;
use crate::route::Headers;
use std::sync::Arc;
use tokio::sync::mpsc;

mod channel;
mod connection;
mod error;
mod handshake;
mod queue;
mod reader;

pub use channel::{
    ChannelCheckpoint, ChannelConnect, ChannelCreate, ChannelDriver, ChannelExchange,
    ChannelExecution, ChannelExecutor, ChannelMode, ChannelObservation, FrameStream,
};
pub use connection::{DirectConnector, WebSocketConnection, WebSocketConnector};
pub use error::{WsError, annotate, to_websocket_url, transport_error};
use handshake::{connect_failure_error, validate_request};
use queue::ByteBudget;
pub use queue::{MessageStream, WsMessage};
use reader::{ReaderCtx, read_loop};

pub mod client;
pub mod proxy;

/// Largest inbound message accepted (`MAX_FRAME_BYTES`).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Inbound messages buffered before the socket reader blocks (backpressure, never drop).
pub const QUEUE_CAPACITY: usize = 256;
/// Bytes buffered (queued but not yet consumed) before the socket reader blocks.
pub const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;

/// `WebSocketTransport.open`: connect with the handshake headers, through the proxy the process environment
/// selects ([`proxy`]).
pub async fn open(url: &str, headers: &Headers) -> Result<WebSocketConnection, AIError> {
    open_with_env(url, headers, &proxy::process_env).await
}

/// [`open`] with an explicit environment lookup for the proxy variables.
pub async fn open_with_env(
    url: &str,
    headers: &Headers,
    env: proxy::Env<'_>,
) -> Result<WebSocketConnection, AIError> {
    let parsed = validate_request(url, headers)?;
    let upgraded = client::connect(&parsed, headers, env)
        .await
        .map_err(|failure| connect_failure_error(url, &parsed, failure))?;
    let deflate = upgraded.deflate;
    let (source, sink) = tokio::io::split(upgraded.io);
    let sink = Arc::new(tokio::sync::Mutex::new(Some(client::Writer {
        io: sink,
        deflate: deflate.map(client::Compressor::new),
    })));
    let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
    let budget = ByteBudget::new();
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read_url = url.to_string();
    let message_url = parsed.to_string();
    let read_closed = closed.clone();
    let read_sink = sink.clone();
    let frames = client::Reader::new(upgraded.leftover, deflate);
    let read_budget = budget.clone();
    let reader = tokio::spawn(read_loop(
        ReaderCtx {
            read_url,
            message_url,
            read_closed,
            read_sink,
            read_budget,
            tx,
        },
        source,
        frames,
    ));
    Ok(WebSocketConnection {
        url: url.to_string(),
        sink,
        messages: parking_lot::Mutex::new(Some(MessageStream { rx, budget })),
        reader: reader.abort_handle(),
        closed,
        deflate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorKind, TransportOperation};

    #[test]
    fn websocket_urls() {
        assert_eq!(
            to_websocket_url("https://api.openai.com/v1/responses").unwrap(),
            "wss://api.openai.com/v1/responses"
        );
        assert_eq!(
            to_websocket_url("http://127.0.0.1:8080/v1/responses?x=1").unwrap(),
            "ws://127.0.0.1:8080/v1/responses?x=1"
        );
        let err = to_websocket_url("ftp://example.com/x").unwrap_err();
        assert_eq!(err.message, "Unsupported WebSocket URL protocol ftp:");
        assert!(
            matches!(&*err.kind, ErrorKind::Transport { code: Some(c), phase: Some(p), .. } if c == "invalid-url" && p == "prepare")
        );
    }

    #[test]
    fn annotate_only_touches_transport_errors() {
        let e = annotate(
            transport_error("x", TransportOperation::Read, WsError::default()),
            "receive",
            "accepted",
        );
        assert!(
            matches!(&*e.kind, ErrorKind::Transport { phase: Some(p), delivery: Some(d), .. } if p == "receive" && d == "accepted")
        );
        let other = annotate(AIError::provider_internal("y"), "receive", "accepted");
        assert_eq!(other.tag(), "ProviderInternal");
    }

    #[tokio::test]
    async fn byte_budget_is_bounded_and_releases() {
        use std::sync::atomic::Ordering;
        use tokio::time::{Duration, timeout};
        let budget = ByteBudget::new();
        // Fill the whole budget, then a further reservation must block (backpressure).
        budget.reserve(MAX_QUEUED_BYTES).await;
        assert_eq!(budget.used.load(Ordering::Acquire), MAX_QUEUED_BYTES);
        assert!(
            timeout(Duration::from_millis(50), budget.reserve(1))
                .await
                .is_err(),
            "reserve must block when the budget is exhausted"
        );
        // Releasing a token unblocks it.
        budget.release(MAX_QUEUED_BYTES);
        timeout(Duration::from_millis(500), budget.reserve(1))
            .await
            .expect("reserve completes after release");
        // A single message larger than the budget is admitted when empty (no deadlock).
        budget.release(1);
        budget.reserve(MAX_QUEUED_BYTES * 2).await;
        assert_eq!(budget.used.load(Ordering::Acquire), MAX_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn message_stream_releases_the_budget() {
        use std::sync::atomic::Ordering;
        let budget = ByteBudget::new();
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let mut stream = MessageStream {
            rx,
            budget: budget.clone(),
        };
        budget.reserve(10).await;
        tx.send(Ok(WsMessage::Text("0123456789".into())))
            .await
            .unwrap();
        assert_eq!(budget.used.load(Ordering::Acquire), 10);
        let message = stream.recv().await.unwrap().unwrap();
        assert_eq!(message, WsMessage::Text("0123456789".into()));
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }

    #[test]
    fn queue_capacity_is_bounded() {
        let (tx, _rx) = mpsc::channel::<u8>(QUEUE_CAPACITY);
        for i in 0..QUEUE_CAPACITY {
            tx.try_send(i as u8).expect("under capacity");
        }
        assert!(tx.try_send(0).is_err(), "capacity must be bounded");
    }
}
