//! One bridge session (`tunnel.ts` `session`): attaches the bridge WebSocket, multiplexes public connections over
//! it with flow control, and forwards each to its route's target.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::{
    AttachError, Closed, End, Event, Fatal, HIGH_WATER_MARK, LOW_WATER_MARK, OnRouteConflict,
    STALLED_CHANNEL_BYTES, Shared, fatal_attach_code, now_ms,
};
use crate::api::USER_AGENT;
use crate::bridge::{self, ServerMessage, code, timing};
use crate::names;
use crate::proxy_protocol;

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

/// Per-session state the event loop's handlers update.
struct Live<'a> {
    shared: &'a Arc<Shared>,
    ready: &'a Arc<Mutex<Option<oneshot::Sender<Closed>>>>,
    outbound: Outbound,
    hostname: String,
    /// The routes sent in the attach message.
    routes: Vec<String>,
    attached: bool,
    last_received: Instant,
    heartbeat: Option<(tokio::time::Interval, Duration)>,
    channels: HashMap<u32, Channel>,
    closed_tx: mpsc::UnboundedSender<ChannelClosed>,
}

impl Live<'_> {
    fn set_connections(&self) {
        self.shared.status.lock().connections = self.channels.len();
    }

    fn on_tick(&mut self) -> Option<End> {
        let idle = self
            .heartbeat
            .as_ref()
            .map(|(_, idle)| *idle)
            .unwrap_or_default();
        if self.last_received.elapsed() > idle {
            return Some(End::Retry {
                error: "bridge idle timeout".into(),
                attached: true,
            });
        }
        self.outbound.control(bridge::ping(now_ms()));
        None
    }

    fn on_channel_closed(&mut self, closed: ChannelClosed) {
        if let Some(code) = closed.reset {
            self.outbound.control(bridge::reset(closed.conn, code));
        }
        if let Some(channel) = self.channels.remove(&closed.conn) {
            self.set_connections();
            self.shared.emit(Event::ConnectionClosed {
                conn: closed.conn,
                route: channel.route,
                error: closed.error,
            });
        }
    }

    fn on_message(&mut self, message: Message) -> Option<End> {
        match message {
            Message::Text(text) => {
                self.last_received = Instant::now();
                let message = bridge::decode_server_message(text.as_str())?;
                if !self.attached {
                    return self.on_unattached_message(message);
                }
                self.on_attached_message(message)
            }
            Message::Binary(data) => {
                self.last_received = Instant::now();
                self.on_data_frame(&data);
                None
            }
            Message::Close(frame) => {
                let (code, reason) = match frame {
                    Some(f) => (u16::from(f.code), f.reason.to_string()),
                    None => (1005, String::new()),
                };
                Some(End::Retry {
                    error: format!("bridge closed: {code} {reason}").trim().to_string(),
                    attached: self.attached,
                })
            }
            _ => None,
        }
    }

    /// Before the bridge attaches only `attached` and `attach error` matter.
    fn on_unattached_message(&mut self, message: ServerMessage) -> Option<End> {
        match message {
            ServerMessage::Attached {
                session,
                routes,
                heartbeat_ms,
                idle_timeout_ms,
            } => {
                self.on_attached(session, routes, heartbeat_ms, idle_timeout_ms);
                None
            }
            ServerMessage::AttachError { code } => {
                let conflict = code == code::ROUTE_CONFLICT;
                if conflict {
                    self.shared.emit(Event::RouteConflict {
                        routes: self.routes.clone(),
                    });
                }
                Some(
                    if fatal_attach_code(&code)
                        || (conflict && self.shared.on_route_conflict == OnRouteConflict::Fail)
                    {
                        End::Fatal(Fatal::Attach(AttachError { code }))
                    } else {
                        End::Retry {
                            error: format!("attach failed: {code}"),
                            attached: false,
                        }
                    },
                )
            }
            _ => None,
        }
    }

    fn on_attached(
        &mut self,
        session: String,
        routes: Vec<String>,
        heartbeat_ms: f64,
        idle_timeout_ms: f64,
    ) {
        self.attached = true;
        let period = Duration::from_millis(heartbeat_ms.max(1000.0) as u64);
        let idle = Duration::from_millis(idle_timeout_ms.max(5000.0) as u64);
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        self.heartbeat = Some((interval, idle));
        {
            let mut status = self.shared.status.lock();
            status.state = "connected".into();
            status.session = Some(session.clone());
            status.last_error = None;
            status.connected_at = Some(now_ms());
        }
        if let Some(tx) = self.ready.lock().take() {
            let _ = tx.send(Ok(()));
        }
        self.shared.emit(Event::Connected { session, routes });
    }

    fn on_attached_message(&mut self, message: ServerMessage) -> Option<End> {
        match message {
            ServerMessage::Open {
                conn, sni, peer, ..
            } => self.on_open(conn, sni, peer),
            ServerMessage::End { conn } => {
                if let Some(channel) = self.channels.get(&conn) {
                    let _ = channel.inbound.send(Inbound::End);
                }
            }
            ServerMessage::Reset { conn, code } => {
                if let Some(channel) = self.channels.remove(&conn) {
                    channel.task.abort();
                    self.set_connections();
                    self.shared.emit(Event::ConnectionClosed {
                        conn,
                        route: channel.route,
                        error: Some(code),
                    });
                }
            }
            ServerMessage::Ping { time_sent } => self.outbound.control(bridge::pong(&time_sent)),
            ServerMessage::Drain { reason } => {
                return Some(End::Retry {
                    error: format!("server draining: {reason}"),
                    attached: true,
                });
            }
            _ => {}
        }
        None
    }

    /// A new public connection: resolve its route and start a channel task for it.
    fn on_open(&mut self, conn: u32, sni: String, peer: String) {
        let shared = self.shared;
        let route = names::route_for_sni(&sni, &self.hostname);
        let resolved = route
            .as_ref()
            .and_then(|r| shared.resolved.lock().get(r).cloned());
        let (Some(route), Some(resolved)) = (route, resolved) else {
            self.outbound
                .control(bridge::reset(conn, code::UNKNOWN_ROUTE));
            return;
        };
        if self.channels.len() >= bridge::MAX_CONNS {
            self.outbound
                .control(bridge::reset(conn, code::TOO_MANY_CONNECTIONS));
            return;
        }
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let tls = shared.tls.lock().clone();
        let preamble = resolved
            .proxy_protocol
            .as_deref()
            .map(|version| proxy_protocol::header(version, &peer, &sni));
        let task = tokio::spawn(channel(
            conn,
            resolved.target,
            preamble,
            tls,
            inbound_rx,
            queued.clone(),
            self.outbound.clone(),
            self.closed_tx.clone(),
        ));
        if let Some(old) = self.channels.insert(
            conn,
            Channel {
                route: route.clone(),
                inbound: inbound_tx,
                queued,
                task: task.abort_handle(),
            },
        ) {
            old.task.abort();
        }
        self.set_connections();
        shared.emit(Event::ConnectionOpened { conn, route, peer });
    }

    /// Payload bytes for a channel; a channel whose local side stalls is reset.
    fn on_data_frame(&mut self, data: &[u8]) {
        let Some((conn, payload)) = bridge::parse_data_frame(data) else {
            return;
        };
        let Some(channel) = self.channels.get(&conn) else {
            return;
        };
        if channel.queued.load(Ordering::SeqCst) > STALLED_CHANNEL_BYTES {
            let channel = self
                .channels
                .remove(&conn)
                .expect("the channel was looked up above");
            channel.task.abort();
            self.outbound
                .control(bridge::reset(conn, code::UPSTREAM_IO_ERROR));
            self.set_connections();
            self.shared.emit(Event::ConnectionClosed {
                conn,
                route: channel.route,
                error: Some("local connection stalled".into()),
            });
            return;
        }
        channel.queued.fetch_add(payload.len(), Ordering::SeqCst);
        let _ = channel
            .inbound
            .send(Inbound::Data(bytes::Bytes::copy_from_slice(payload)));
    }
}

/// Terminates TLS for one public connection and forwards it to the target, after writing `preamble` (a PROXY
/// protocol header) when the route has one.
#[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
async fn channel(
    conn: u32,
    target: names::Target,
    preamble: Option<Vec<u8>>,
    tls: Arc<rustls::ServerConfig>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    queued: Arc<AtomicUsize>,
    outbound: Outbound,
    closed: mpsc::UnboundedSender<ChannelClosed>,
) {
    let (tls_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (mut bridge_read, mut bridge_write) = tokio::io::split(bridge_side);
    // Relay bytes (and the relay's half-close) into the TLS session.
    let pump_in = tokio::spawn(async move {
        while let Some(item) = inbound.recv().await {
            match item {
                Inbound::Data(bytes) => {
                    let n = bytes.len();
                    let ok = bridge_write.write_all(&bytes).await.is_ok();
                    queued.fetch_sub(n, Ordering::SeqCst);
                    if !ok {
                        break;
                    }
                }
                Inbound::End => {
                    let _ = bridge_write.shutdown().await;
                    break;
                }
            }
        }
        // Keep the write half open until the session ends the channel (a dropped half would read as EOF).
        std::future::pending::<()>().await;
    });
    // TLS records to the relay; the TLS side's end becomes `end` (unless the channel failed, which resets instead).
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out = outbound.clone();
    let pump_failed = failed.clone();
    let pump_out = tokio::spawn(async move {
        let mut buffer = vec![0u8; bridge::MAX_PAYLOAD_SIZE];
        loop {
            match bridge_read.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.data(conn, &buffer[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
        if !pump_failed.load(Ordering::SeqCst) {
            out.control(bridge::end(conn));
        }
    });
    let result = forward(tls_side, target, preamble, tls, &failed).await;
    let report = match result {
        Ok(()) => {
            let _ = pump_out.await;
            ChannelClosed {
                conn,
                error: None,
                reset: None,
            }
        }
        Err((code, error)) => {
            pump_out.abort();
            ChannelClosed {
                conn,
                error: Some(error),
                reset: Some(code),
            }
        }
    };
    pump_in.abort();
    let _ = closed.send(report);
}

/// Runs one connection. On failure `failed` is set before the TLS side is dropped, so its end is not reported.
async fn forward(
    io: tokio::io::DuplexStream,
    target: names::Target,
    preamble: Option<Vec<u8>>,
    tls: Arc<rustls::ServerConfig>,
    failed: &std::sync::atomic::AtomicBool,
) -> Result<(), (&'static str, String)> {
    let fail = |code: &'static str, error: String| {
        failed.store(true, Ordering::SeqCst);
        (code, error)
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    let secure = match acceptor.accept(io).into_fallible().await {
        Ok(secure) => secure,
        Err((e, io)) => {
            let error = fail(code::UPSTREAM_IO_ERROR, e.to_string());
            drop(io);
            return Err(error);
        }
    };
    let host = target.host.clone();
    let upstream = match tokio::net::TcpStream::connect((host.as_str(), target.port)).await {
        Ok(upstream) => upstream,
        Err(e) => return Err(fail(code::UPSTREAM_CONNECT_FAILED, e.to_string())),
    };
    let _ = upstream.set_nodelay(true);
    let (mut tls_read, mut tls_write) = tokio::io::split(secure);
    let (mut up_read, mut up_write) = upstream.into_split();
    if let Some(preamble) = preamble
        && let Err(e) = up_write.write_all(&preamble).await
    {
        return Err(fail(code::UPSTREAM_IO_ERROR, e.to_string()));
    }
    // Public to local. Like Node, a client that closes without close_notify has simply ended.
    let inbound = async {
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            let n = match tls_read.read(&mut buffer).await {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
                Err(e) => return Err(e),
            };
            if n == 0 {
                let _ = up_write.shutdown().await;
                return Ok(());
            }
            up_write.write_all(&buffer[..n]).await?;
        }
    };
    // Local to public; the local end closes the TLS session.
    let outbound = async {
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            let n = up_read.read(&mut buffer).await?;
            if n == 0 {
                let _ = tls_write.shutdown().await;
                return Ok::<(), std::io::Error>(());
            }
            tls_write.write_all(&buffer[..n]).await?;
            tls_write.flush().await?;
        }
    };
    match tokio::try_join!(inbound, outbound) {
        Ok(_) => Ok(()),
        Err(e) => Err(fail(code::UPSTREAM_IO_ERROR, e.to_string())),
    }
}
