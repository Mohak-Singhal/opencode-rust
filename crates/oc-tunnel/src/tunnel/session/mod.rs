//! One bridge session (`tunnel.ts` `session`): attaches the bridge WebSocket, multiplexes public connections over
//! it with flow control, and forwards each to its route's target.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::{Closed, End, Event, Fatal, HIGH_WATER_MARK, LOW_WATER_MARK, Shared};
use crate::api::USER_AGENT;
use crate::bridge::{self, timing};

mod live;

use live::Live;

/// The bridge WebSocket's send queue, with the byte count Bun reports as `bufferedAmount`.
#[derive(Clone)]
struct Outbound {
    tx: mpsc::UnboundedSender<Message>,
    buffered: Arc<AtomicUsize>,
    drained: Arc<Notify>,
    open: watch::Receiver<bool>,
}

impl Outbound {
    fn is_open(&self) -> bool {
        *self.open.borrow()
    }

    fn control(&self, text: String) {
        if self.is_open() {
            let _ = self.tx.send(Message::Text(text.into()));
        }
    }

    /// Sends data for a connection and waits while the WebSocket holds more than the high-water mark.
    async fn data(&self, conn: u32, data: &[u8]) -> Result<(), ()> {
        if !self.is_open() {
            return Err(());
        }
        for chunk in data.chunks(bridge::MAX_PAYLOAD_SIZE) {
            let frame = bridge::build_data_frame(conn, chunk);
            self.buffered.fetch_add(frame.len(), Ordering::SeqCst);
            if self.tx.send(Message::Binary(frame.into())).is_err() {
                return Err(());
            }
        }
        if self.buffered.load(Ordering::SeqCst) < HIGH_WATER_MARK {
            return Ok(());
        }
        let mut open = self.open.clone();
        loop {
            let notified = self.drained.notified();
            if self.buffered.load(Ordering::SeqCst) <= LOW_WATER_MARK || !self.is_open() {
                return Ok(());
            }
            tokio::select! {
                _ = notified => {}
                _ = open.wait_for(|v| !*v) => return Ok(()),
            }
        }
    }
}

enum Inbound {
    Data(bytes::Bytes),
    End,
}

struct Channel {
    route: String,
    inbound: mpsc::UnboundedSender<Inbound>,
    queued: Arc<AtomicUsize>,
    task: tokio::task::AbortHandle,
}

/// A channel's report to its session once it has fully closed.
struct ChannelClosed {
    conn: u32,
    error: Option<String>,
    /// The reset to send first (`destroy(code, notify = true)`).
    reset: Option<&'static str>,
}

type BridgeSocket = WebSocketStream<crate::ws::Io>;
type BridgeSink = SplitSink<BridgeSocket, Message>;

pub(super) async fn session(
    shared: &Arc<Shared>,
    ready: &Arc<Mutex<Option<oneshot::Sender<Closed>>>>,
) -> End {
    let (interrupt_tx, mut interrupt_rx) = oneshot::channel();
    *shared.interrupt.lock() = Some(interrupt_tx);
    if shared.is_shutdown() {
        shared.interrupt.lock().take();
        return End::Shutdown;
    }
    let attach_deadline =
        tokio::time::Instant::now() + Duration::from_millis(timing::CONNECT_TIMEOUT_MS);
    let (id, token, hostname) = {
        let identity = shared.identity.lock();
        (
            identity.id.clone(),
            identity.token.clone(),
            identity.hostname.clone(),
        )
    };
    let socket = match connect_bridge(shared, &id, attach_deadline, &mut interrupt_rx).await {
        Ok(socket) => socket,
        Err(end) => return end,
    };
    let (sink, mut stream) = socket.split();

    let (open_tx, open_rx) = watch::channel(true);
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Message>();
    let outbound = Outbound {
        tx: out_tx,
        buffered: Arc::new(AtomicUsize::new(0)),
        drained: Arc::new(Notify::new()),
        open: open_rx,
    };
    let (close_tx, close_rx) = oneshot::channel::<()>();
    let writer = spawn_writer(sink, out_rx, &outbound, close_rx);

    let mut routes: Vec<String> = shared.routes.lock().keys().cloned().collect();
    routes.sort();
    outbound.control(bridge::attach(&token, &routes));

    let (closed_tx, mut closed_rx) = mpsc::unbounded_channel::<ChannelClosed>();
    let mut live = Live {
        shared,
        ready,
        outbound,
        hostname,
        routes,
        attached: false,
        last_received: Instant::now(),
        heartbeat: None,
        channels: HashMap::new(),
        closed_tx,
    };

    let end = loop {
        let tick = next_tick(&mut live.heartbeat);
        let deadline = async {
            if live.attached {
                std::future::pending::<()>().await
            } else {
                tokio::time::sleep_until(attach_deadline).await
            }
        };
        tokio::select! {
            end = &mut interrupt_rx => break end.unwrap_or(End::Shutdown),
            _ = deadline => break End::Retry { error: "bridge attach timed out".into(), attached: false },
            _ = tick => {
                if let Some(end) = live.on_tick() {
                    break end;
                }
            }
            closed = closed_rx.recv() => {
                let Some(closed) = closed else { continue };
                live.on_channel_closed(closed);
            }
            message = stream.next() => {
                let message = match message {
                    Some(Ok(m)) => m,
                    Some(Err(_)) | None => break End::Retry { error: "bridge closed: 1006".into(), attached: live.attached },
                };
                if let Some(end) = live.on_message(message) {
                    break end;
                }
            }
        }
    };
    shared.interrupt.lock().take();
    // Tear down: channels see the bridge disconnect, then the socket closes with 1000.
    let _ = open_tx.send(false);
    for (conn, channel) in live.channels.drain() {
        channel.task.abort();
        shared.emit(Event::ConnectionClosed {
            conn,
            route: channel.route,
            error: Some("bridge disconnected".into()),
        });
    }
    let _ = close_tx.send(());
    if let Ok(Ok(mut sink)) = tokio::time::timeout(Duration::from_secs(2), writer).await {
        let _ = sink.close().await;
    }
    end
}

/// Opens the bridge WebSocket, or returns the `End` that stops the session (bad proxy, failure, timeout, interrupt).
async fn connect_bridge(
    shared: &Arc<Shared>,
    id: &str,
    attach_deadline: tokio::time::Instant,
    interrupt_rx: &mut oneshot::Receiver<End>,
) -> Result<BridgeSocket, End> {
    let url = shared.api.connect_url(id);
    let proxy = match shared.api.transport().bridge_proxy(&url) {
        Ok(proxy) => proxy,
        Err(message) => {
            // The environment selects a proxy the bridge cannot use; retrying will not help.
            shared.interrupt.lock().take();
            return Err(End::Fatal(Fatal::Error(message)));
        }
    };
    let connecting = crate::ws::connect(
        &url,
        bridge::WEBSOCKET_SUBPROTOCOL,
        &[("User-Agent", USER_AGENT)],
        proxy.as_ref(),
    );
    tokio::select! {
        result = connecting => match result {
            Ok(socket) => Ok(socket),
            Err(failed) => {
                shared.interrupt.lock().take();
                Err(End::Retry { error: format!("bridge closed: {} {}", failed.code, failed.reason).trim().to_string(), attached: false })
            }
        },
        _ = tokio::time::sleep_until(attach_deadline) => {
            shared.interrupt.lock().take();
            Err(End::Retry { error: "bridge attach timed out".into(), attached: false })
        }
        end = interrupt_rx => Err(end.unwrap_or(End::Shutdown)),
    }
}

/// The writer: sends queued frames in order and reports drained bytes. Resolves to the sink for closing.
fn spawn_writer(
    mut sink: BridgeSink,
    mut out_rx: mpsc::UnboundedReceiver<Message>,
    outbound: &Outbound,
    close_rx: oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<BridgeSink> {
    let writer_buffered = outbound.buffered.clone();
    let writer_drained = outbound.drained.clone();
    tokio::spawn(async move {
        let mut close_rx = close_rx;
        loop {
            tokio::select! {
                biased;
                message = out_rx.recv() => {
                    let Some(message) = message else { break };
                    let size = if let Message::Binary(b) = &message { b.len() } else { 0 };
                    let sent = sink.send(message).await;
                    if size > 0 {
                        writer_buffered.fetch_sub(size, Ordering::SeqCst);
                        writer_drained.notify_waiters();
                    }
                    if sent.is_err() {
                        break;
                    }
                }
                _ = &mut close_rx => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })))
                        .await;
                    let _ = sink.flush().await;
                    break;
                }
            }
        }
        sink
    })
}

/// Waits for the next heartbeat tick, or forever before the bridge has attached.
async fn next_tick(heartbeat: &mut Option<(tokio::time::Interval, Duration)>) {
    match heartbeat.as_mut() {
        Some((interval, _)) => {
            interval.tick().await;
        }
        None => std::future::pending().await,
    }
}
