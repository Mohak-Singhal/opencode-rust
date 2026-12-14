//! Inbound message queue: the byte budget that applies backpressure and the `MessageStream` consumers read.

use super::MAX_QUEUED_BYTES;
use crate::error::AIError;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Normalise a message length for budget accounting: at least one unit, and never more
/// than the whole budget so a single oversized message can always be admitted when empty.
fn budget_bytes(bytes: usize) -> usize {
    bytes.clamp(1, MAX_QUEUED_BYTES)
}

/// Per-connection byte budget: the reader reserves bytes before enqueueing; the consumer
/// releases them when it takes a message. `reserve` awaits while the budget is exhausted,
/// which is the backpressure the reader (and therefore TCP) sees.
pub(super) struct ByteBudget {
    pub(super) used: std::sync::atomic::AtomicUsize,
    notify: tokio::sync::Notify,
}

impl ByteBudget {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            used: std::sync::atomic::AtomicUsize::new(0),
            notify: tokio::sync::Notify::new(),
        })
    }

    pub(super) async fn reserve(&self, bytes: usize) {
        let bytes = budget_bytes(bytes);
        loop {
            let current = self.used.load(std::sync::atomic::Ordering::Acquire);
            if current.saturating_add(bytes) > MAX_QUEUED_BYTES {
                self.notify.notified().await;
                continue;
            }
            if self
                .used
                .compare_exchange(
                    current,
                    current + bytes,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok()
            {
                return;
            }
        }
    }

    pub(super) fn release(&self, bytes: usize) {
        let bytes = budget_bytes(bytes);
        self.used
            .fetch_sub(bytes, std::sync::atomic::Ordering::AcqRel);
        self.notify.notify_waiters();
    }
}

/// The inbound message queue (`WebSocketConnection::take_messages`). Releases the byte
/// budget as messages are consumed, so `MAX_QUEUED_BYTES` bounds queued-unread bytes.
pub struct MessageStream {
    pub(super) rx: mpsc::Receiver<Result<WsMessage, AIError>>,
    pub(super) budget: Arc<ByteBudget>,
}

impl MessageStream {
    pub async fn recv(&mut self) -> Option<Result<WsMessage, AIError>> {
        let item = self.rx.recv().await;
        match &item {
            Some(Ok(message)) => self.budget.release(message.len()),
            Some(Err(_)) => self.budget.release(1),
            None => {}
        }
        item
    }
}

/// An inbound WebSocket message.
#[derive(Debug, Clone, PartialEq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
}

impl WsMessage {
    fn len(&self) -> usize {
        match self {
            WsMessage::Text(text) => text.len(),
            WsMessage::Binary(bytes) => bytes.len(),
        }
    }
}
