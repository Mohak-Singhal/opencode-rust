//! Channel plumbing for `SessionModelTransport`: queue budgets, channel and owner state, exchange guards, and error helpers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Instant;

use oc_ai::AIError;
use oc_ai::error::{ErrorKind, TransportOperation};
use oc_ai::route::Headers;
use oc_ai::route::websocket::{
    ChannelCheckpoint, ChannelExchange, DirectConnector, FrameStream, WebSocketConnection,
    WebSocketConnector, WsError, transport_error,
};
use parking_lot::Mutex;
use sha2::Digest;
use tokio::sync::mpsc;

use super::MAX_STREAM_FAILURES;

pub(super) const SEND_ATTEMPTED: u8 = 0;

pub(super) const PROVIDER_OBSERVED: u8 = 1;

pub(super) const TERMINAL: u8 = 2;

/// Data frames buffered per exchange before the socket pump blocks (backpressure, never drop).
pub(super) const DATA_QUEUE_CAPACITY: usize = 256;

/// Bytes buffered (queued but unread) per exchange before the pump blocks.
pub(super) const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;

/// Normalise a message length for budget accounting: at least one unit, and never more
/// than the whole budget so a single oversized message can always be admitted when empty.
pub(super) fn budget_bytes(bytes: usize) -> usize {
    bytes.clamp(1, MAX_QUEUED_BYTES)
}

/// Per-exchange byte budget: the pump reserves bytes before enqueueing; the frame stream
/// releases them when it takes a message. `reserve` awaits while exhausted, which is the
/// backpressure the socket pump (and therefore the socket read loop) sees.
pub(super) struct Budget {
    pub(super) used: std::sync::atomic::AtomicUsize,
    pub(super) notify: tokio::sync::Notify,
}

impl Budget {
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

/// Out-of-band terminal/error delivery. `poison` and `release_channel` run from `Drop`
/// (sync), so they cannot await a bounded channel; this one-slot mailbox holds at most one
/// terminal event, wakes the consumer, and cannot be lost or grow without bound.
pub(super) struct Control {
    pub(super) slot: parking_lot::Mutex<Option<Result<String, AIError>>>,
    pub(super) notify: tokio::sync::Notify,
}

impl Control {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: parking_lot::Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        })
    }

    pub(super) fn set(&self, item: Result<String, AIError>) {
        *self.slot.lock() = Some(item);
        self.notify.notify_waiters();
    }

    pub(super) fn take(&self) -> Option<Result<String, AIError>> {
        self.slot.lock().take()
    }
}

pub(super) enum Received {
    Control(Result<String, AIError>),
    Data(String),
    Closed,
}

/// Next item for the frame stream: an out-of-band terminal/error (close/poison) has
/// priority; otherwise the next data frame. The re-check after creating `notified` closes
/// the wakeup race, so a terminal set between polls is never missed.
pub(super) async fn next_channel_item(guard: &mut ExchangeGuard) -> Received {
    loop {
        if let Some(item) = guard.control.take() {
            return Received::Control(item);
        }
        let notified = guard.control.notify.notified();
        tokio::pin!(notified);
        if let Some(item) = guard.control.take() {
            return Received::Control(item);
        }
        tokio::select! {
            biased;
            _ = &mut notified => continue,
            item = guard.rx.recv() => {
                return match item {
                    Some(text) => Received::Data(text),
                    None => Received::Closed,
                };
            }
        }
    }
}

pub(super) struct Active {
    pub(super) id: u64,
    pub(super) tx: mpsc::Sender<String>,
    pub(super) delivery: Arc<AtomicU8>,
    pub(super) budget: Arc<Budget>,
    pub(super) control: Arc<Control>,
}

#[derive(Default)]
pub(super) struct ChannelState {
    pub(super) active: Option<Active>,
    pub(super) closing: bool,
    pub(super) checkpoint: Option<ChannelCheckpoint>,
    pub(super) pending: Option<(u64, ChannelCheckpoint)>,
}

pub(super) struct Channel {
    pub(super) affinity: String,
    pub(super) connection: WebSocketConnection,
    pub(super) opened_at: Instant,
    pub(super) state: Mutex<ChannelState>,
    pub(super) reader: Mutex<Option<tokio::task::AbortHandle>>,
}

#[derive(Default)]
pub(super) struct OwnerState {
    pub(super) closed: bool,
    pub(super) http_fallback: bool,
    pub(super) stream_failures: u32,
    pub(super) channel: Option<Arc<Channel>>,
}

pub(super) struct Owner {
    pub(super) lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) state: Mutex<OwnerState>,
}

/// The process-wide session transport (`SessionModelTransport.Service`).
pub struct SessionModelTransport {
    pub(super) connector: Arc<dyn WebSocketConnector>,
    pub(super) states: Mutex<HashMap<String, Arc<Owner>>>,
    pub(super) ids: AtomicU64,
}

impl Default for SessionModelTransport {
    fn default() -> Self {
        Self::new(Arc::new(DirectConnector))
    }
}

pub(super) fn same(a: &Option<Arc<Channel>>, b: &Arc<Channel>) -> bool {
    a.as_ref().is_some_and(|a| Arc::ptr_eq(a, b))
}

pub(super) fn accepted(delivery: u8) -> bool {
    delivery == PROVIDER_OBSERVED || delivery == TERMINAL
}

pub(super) fn error_code(error: &AIError) -> Option<&str> {
    match &*error.kind {
        ErrorKind::Transport { code, .. } => code.as_deref(),
        _ => None,
    }
}

pub(super) fn error_phase(error: &AIError) -> Option<&str> {
    match &*error.kind {
        ErrorKind::Transport { phase, .. } => phase.as_deref(),
        _ => None,
    }
}

pub(super) fn error_delivery(error: &AIError) -> Option<&str> {
    match &*error.kind {
        ErrorKind::Transport { delivery, .. } => delivery.as_deref(),
        _ => None,
    }
}

/// `affinity`: the socket URL and a digest of the sorted handshake headers.
pub(super) fn affinity(url: &str, headers: &Headers) -> String {
    let mut entries: Vec<(&String, &String)> = headers.iter().collect();
    entries.sort_by(|a, b| oc_schema::collate::locale_compare(a.0, b.0));
    let json = serde_json::to_string(
        &entries
            .iter()
            .map(|(k, v)| [k.as_str(), v.as_str()])
            .collect::<Vec<_>>(),
    )
    .unwrap_or_default();
    format!(
        "{url}:{}",
        hex::encode(sha2::Sha256::digest(json.as_bytes()))
    )
}

pub(super) fn close_channel(owner: &Owner, channel: &Arc<Channel>) {
    if release_channel(owner, channel) {
        channel.connection.close();
    }
}

/// `closeChannel` without closing the socket: detach the channel and fail its active exchange.
/// False when the channel was already closing.
pub(super) fn release_channel(owner: &Owner, channel: &Arc<Channel>) -> bool {
    {
        let mut o = owner.state.lock();
        if same(&o.channel, channel) {
            o.channel = None;
        }
    }
    let active = {
        let mut c = channel.state.lock();
        if c.closing {
            return false;
        }
        c.closing = true;
        c.active
            .as_ref()
            .map(|a| (a.control.clone(), a.delivery.load(Ordering::SeqCst)))
    };
    if let Some(reader) = channel.reader.lock().take() {
        reader.abort();
    }
    if let Some((control, delivery)) = active {
        control.set(Err(transport_error(
            "Session WebSocket closed",
            TransportOperation::Read,
            WsError {
                code: Some("close"),
                phase: Some("close"),
                delivery: Some(if accepted(delivery) {
                    "accepted"
                } else {
                    "ambiguous"
                }),
                ..Default::default()
            },
        )));
    }
    tracing::debug!(sessionTransport = "websocket", "session websocket closed");
    true
}

/// A socket that keeps dying mid-exchange costs a retry every step; after enough consecutive losses the
/// session stays on HTTP.
pub(super) fn stream_failure(owner: &Owner) {
    let mut o = owner.state.lock();
    o.stream_failures += 1;
    if o.stream_failures < MAX_STREAM_FAILURES {
        return;
    }
    o.http_fallback = true;
    tracing::warn!(
        sessionTransport = "websocket",
        failures = o.stream_failures,
        "session websocket failed repeatedly; using http"
    );
}

pub(super) fn poison(owner: &Owner, channel: &Arc<Channel>, error: AIError) {
    {
        let mut o = owner.state.lock();
        if same(&o.channel, channel) {
            o.channel = None;
        }
    }
    let active = {
        let mut c = channel.state.lock();
        if c.closing {
            return;
        }
        c.closing = true;
        c.active.as_ref().map(|a| a.control.clone())
    };
    tracing::debug!(sessionTransport = "websocket", code = ?error_code(&error), active = active.is_some(), "session websocket poisoned");
    if let Some(control) = active {
        control.set(Err(error));
        stream_failure(owner);
    }
    if let Some(reader) = channel.reader.lock().take() {
        reader.abort();
    }
    channel.connection.close();
}

/// Closes the channel when the exchange start is abandoned midway (`Effect.onInterrupt`).
pub(super) struct CloseOnDrop<'a> {
    pub(super) owner: &'a Arc<Owner>,
    pub(super) channel: &'a Arc<Channel>,
    pub(super) armed: bool,
}

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            close_channel(self.owner, self.channel);
        }
    }
}

/// The end of one exchange (`Stream.ensuring` in `start`): success keeps the socket (closing it after
/// an error frame), anything else drops the staged checkpoint and poisons the socket.
pub(super) struct ExchangeGuard {
    pub(super) owner: Arc<Owner>,
    pub(super) channel: Arc<Channel>,
    pub(super) active: u64,
    pub(super) delivery: Arc<AtomicU8>,
    pub(super) rx: mpsc::Receiver<String>,
    pub(super) budget: Arc<Budget>,
    pub(super) control: Arc<Control>,
    pub(super) terminal: Option<&'static str>,
    pub(super) url: String,
    pub(super) done: bool,
}

impl ExchangeGuard {
    pub(super) fn ensure(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        {
            let mut c = self.channel.state.lock();
            if c.active.as_ref().is_some_and(|a| a.id == self.active) {
                c.active = None;
            }
        }
        let pending = self.rx.len();
        self.rx.close();
        if let Some(terminal) = self.terminal
            && pending == 0
        {
            self.owner.state.lock().stream_failures = 0;
            tracing::debug!(
                sessionTransport = "websocket",
                r#type = terminal,
                "session websocket exchange ended"
            );
            // The Codex backend stops serving a connection after any error frame: the next request is never
            // answered and the socket dies with 1006. api.openai.com keeps it open, so reconnecting costs one
            // handshake there. Drop the socket after every error so retries never race that.
            if terminal != "completed" && terminal != "incomplete" {
                close_channel(&self.owner, &self.channel);
            }
            return;
        }
        {
            let mut c = self.channel.state.lock();
            c.checkpoint = None;
            c.pending = None;
        }
        let error = if self.terminal.is_some() {
            transport_error(
                "WebSocket data arrived after the terminal event",
                TransportOperation::Read,
                WsError {
                    url: Some(&self.url),
                    code: Some("idle-data"),
                    phase: Some("receive"),
                    delivery: Some("accepted"),
                    ..Default::default()
                },
            )
        } else {
            let delivery = if self.delivery.load(Ordering::SeqCst) == PROVIDER_OBSERVED {
                "accepted"
            } else {
                "ambiguous"
            };
            transport_error(
                "Session WebSocket exchange did not reach a terminal event",
                TransportOperation::Read,
                WsError {
                    url: Some(&self.url),
                    code: Some("incomplete"),
                    phase: Some("receive"),
                    delivery: Some(delivery),
                    ..Default::default()
                },
            )
        };
        poison(&self.owner, &self.channel, error);
    }
}

impl Drop for ExchangeGuard {
    fn drop(&mut self) {
        self.ensure();
    }
}

/// What `start` hands back: the frames and the success acknowledgement.
pub(super) struct Started {
    pub(super) frames: FrameStream,
    pub(super) complete: Box<dyn FnOnce() + Send>,
}

pub(super) fn fallback(exchange: ChannelExchange) -> Started {
    Started {
        frames: (exchange.fallback)(),
        complete: Box::new(|| {}),
    }
}

/// A rejected oversized request (close 1009 before the provider answered) moves the session to HTTP.
pub(super) fn too_large(error: &AIError) -> bool {
    error_code(error) == Some("1009") && error_delivery(error) == Some("rejected")
}
