//! Bounded server-side WebSocket-to-TCP multiplexer for browser stream tunnels.
//!
//! The socket adapter belongs to `oc-server`; this module owns the wire state, stream windows,
//! verified egress connections and teardown. All outbound frames are written by this task.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::egress::{EgressError, Policy, Target};
use super::stream_wire::{self, Frame, ResetCode};

const MAX_STREAMS: usize = 128;
const MAX_PENDING_CONNECTS: usize = 32;
const MAX_BUFFERED_BYTES: usize = 8 * 1024 * 1024;
const MAX_BUFFERED_PER_STREAM: usize = 512 * 1024;
const EVENT_QUEUE: usize = 512;
const OUT_CHUNK: usize = stream_wire::DATA_CHUNK_BYTES;
const WINDOW: u32 = stream_wire::DEFAULT_STREAM_WINDOW_BYTES;
const CREDIT_BATCH: u32 = 256 * 1024;

#[async_trait]
pub trait BinarySocket: Send {
    /// `None` means the peer closed. Text frames are returned as an error.
    async fn recv(&mut self) -> Option<Result<Vec<u8>, String>>;
    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String>;
    async fn close(&mut self, code: u16, reason: &str);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseInfo {
    pub code: u16,
    pub reason: String,
}

enum Event {
    Connected(u32, Result<TcpStream, EgressError>),
    Data(u32, Vec<u8>),
    Eof(u32),
    ReadError(u32),
}

struct Stream {
    writer: OwnedWriteHalf,
    send_window: u32,
    recv_window: u32,
    consumed: u32,
    pending: VecDeque<Vec<u8>>,
    pending_bytes: usize,
    read_task: JoinHandle<()>,
    write_ended: bool,
    read_ended: bool,
}

/// How the serve loop proceeds after handling one input.
enum Flow {
    Next,
    /// Leave the loop and close as "peer closed".
    End,
    /// The socket is already closed; return this.
    Close(CloseInfo),
}

/// One attachment's wire state.
struct Mux {
    socket: Box<dyn BinarySocket>,
    policy: Arc<Mutex<Policy>>,
    tx: mpsc::Sender<Event>,
    streams: HashMap<u32, Stream>,
    opening_windows: HashMap<u32, u32>,
    pending_connects: usize,
    buffered_bytes: usize,
}

/// Runs one attachment's stream session until either WebSocket endpoint closes.
pub async fn serve(
    socket: Box<dyn BinarySocket>,
    policy: Arc<Mutex<Policy>>,
    cancel: CancellationToken,
) -> CloseInfo {
    let (tx, mut events) = mpsc::channel::<Event>(EVENT_QUEUE);
    let mut mux = Mux {
        socket,
        policy,
        tx,
        streams: HashMap::new(),
        opening_windows: HashMap::new(),
        pending_connects: 0,
        buffered_bytes: 0,
    };
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                mux.abort_streams();
                mux.socket.close(4001, "attachment closed").await;
                return CloseInfo { code: 4001, reason: "attachment closed".into() };
            }
            incoming = mux.socket.recv() => {
                let Some(incoming) = incoming else { break };
                match mux.on_incoming(incoming).await {
                    Flow::Next => {}
                    Flow::End => break,
                    Flow::Close(info) => return info,
                }
            }
            event = events.recv() => {
                let Some(event) = event else { continue };
                if let Flow::End = mux.on_event(event).await { break }
            }
        }
    }
    mux.abort_streams();
    CloseInfo {
        code: 1000,
        reason: "peer closed".into(),
    }
}

impl Mux {
    fn abort_streams(&mut self) {
        for (_, stream) in self.streams.drain() {
            stream.read_task.abort();
        }
    }

    /// Sends GOAWAY(protocol error) and closes the socket with `code`.
    async fn protocol_close(&mut self, code: u16, reason: &str) -> Flow {
        let _ = send(
            &mut *self.socket,
            Frame::GoAway {
                code: ResetCode::ProtocolError,
                reason: reason.into(),
            },
        )
        .await;
        self.socket.close(code, reason).await;
        Flow::Close(CloseInfo {
            code,
            reason: reason.into(),
        })
    }

    async fn reset(&mut self, stream_id: u32, code: ResetCode, reason: &str) {
        let _ = send(&mut *self.socket, reset(stream_id, code, reason)).await;
    }

    /// Resets the stream and forgets its state.
    async fn drop_stream(&mut self, stream_id: u32, code: ResetCode, reason: &str) {
        remove_stream(&mut self.streams, stream_id, &mut self.buffered_bytes);
        self.reset(stream_id, code, reason).await;
    }

    async fn on_incoming(&mut self, incoming: Result<Vec<u8>, String>) -> Flow {
        let raw = match incoming {
            Ok(raw) => raw,
            Err(_) => return self.protocol_close(1003, "binary frames required").await,
        };
        let frame = match stream_wire::decode(&raw) {
            Ok(frame) => frame,
            Err(_) => return self.protocol_close(1002, "invalid frame").await,
        };
        match frame {
            Frame::Open {
                stream_id,
                host,
                port,
                initial_window,
            } => {
                self.on_open(stream_id, host, port, initial_window).await;
            }
            Frame::Data { stream_id, data } => self.on_data(stream_id, data).await,
            Frame::WindowUpdate { stream_id, delta } => {
                self.on_window_update(stream_id, delta).await
            }
            Frame::Fin { stream_id } => self.on_fin(stream_id).await,
            Frame::Reset { stream_id, .. } => {
                self.opening_windows.remove(&stream_id);
                remove_stream(&mut self.streams, stream_id, &mut self.buffered_bytes);
            }
            Frame::Ping { token } => {
                let _ = send(&mut *self.socket, Frame::Pong { token }).await;
            }
            Frame::Pong { .. } => {}
            Frame::GoAway { code, reason } => {
                self.abort_streams();
                self.socket.close(1000, "peer sent GOAWAY").await;
                let _ = reason;
                return Flow::Close(CloseInfo {
                    code: code as u16,
                    reason: "peer sent GOAWAY".into(),
                });
            }
            Frame::Opened { .. } => return self.protocol_close(1002, "client sent OPENED").await,
        }
        Flow::Next
    }

    async fn on_open(&mut self, stream_id: u32, host: String, port: u16, initial_window: u32) {
        if self.streams.contains_key(&stream_id) {
            self.reset(stream_id, ResetCode::ProtocolError, "duplicate stream ID")
                .await;
            return;
        }
        if self.streams.len() + self.pending_connects >= MAX_STREAMS
            || self.pending_connects >= MAX_PENDING_CONNECTS
        {
            self.reset(stream_id, ResetCode::LimitExceeded, "stream limit reached")
                .await;
            return;
        }
        self.pending_connects += 1;
        self.opening_windows.insert(stream_id, initial_window);
        let tx = self.tx.clone();
        let policy = self.policy.clone();
        tokio::spawn(async move {
            let policy = policy.lock().await.clone();
            let result = policy.connect(&Target { host, port }).await;
            let _ = tx.send(Event::Connected(stream_id, result)).await;
        });
    }

    async fn on_data(&mut self, stream_id: u32, data: Vec<u8>) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            self.reset(stream_id, ResetCode::ProtocolError, "unknown stream")
                .await;
            return;
        };
        if data.len() as u32 > stream.recv_window || stream.write_ended {
            self.drop_stream(
                stream_id,
                ResetCode::ProtocolError,
                "receive window exceeded",
            )
            .await;
            return;
        }
        stream.recv_window -= data.len() as u32;
        if stream.writer.write_all(&data).await.is_err() {
            self.drop_stream(stream_id, ResetCode::InternalError, "TCP write failed")
                .await;
            return;
        }
        stream.consumed = stream.consumed.saturating_add(data.len() as u32);
        if stream.consumed >= CREDIT_BATCH || stream.recv_window == 0 {
            let delta = stream.consumed;
            stream.consumed = 0;
            stream.recv_window = stream
                .recv_window
                .saturating_add(delta)
                .min(stream_wire::MAX_STREAM_WINDOW_BYTES);
            let _ = send(&mut *self.socket, Frame::WindowUpdate { stream_id, delta }).await;
        }
    }

    async fn on_window_update(&mut self, stream_id: u32, delta: u32) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            self.reset(stream_id, ResetCode::ProtocolError, "unknown stream")
                .await;
            return;
        };
        if stream.send_window.saturating_add(delta) > stream_wire::MAX_STREAM_WINDOW_BYTES {
            self.drop_stream(stream_id, ResetCode::ProtocolError, "send window overflow")
                .await;
            return;
        }
        stream.send_window += delta;
        flush_pending(
            &mut *self.socket,
            stream_id,
            stream,
            &mut self.buffered_bytes,
        )
        .await;
    }

    async fn on_fin(&mut self, stream_id: u32) {
        if let Some(stream) = self.streams.get_mut(&stream_id) {
            if !stream.write_ended {
                stream.write_ended = true;
                let _ = stream.writer.shutdown().await;
            }
            if stream.read_ended {
                remove_stream(&mut self.streams, stream_id, &mut self.buffered_bytes);
            }
        } else {
            self.reset(stream_id, ResetCode::ProtocolError, "unknown stream")
                .await;
        }
    }

    async fn on_event(&mut self, event: Event) -> Flow {
        match event {
            Event::Connected(id, result) => return self.on_connected(id, result).await,
            Event::Data(id, data) => return self.on_tcp_data(id, data).await,
            Event::Eof(id) => {
                if let Some(stream) = self.streams.get_mut(&id) {
                    stream.read_ended = true;
                    let _ = send(&mut *self.socket, Frame::Fin { stream_id: id }).await;
                    if stream.write_ended {
                        remove_stream(&mut self.streams, id, &mut self.buffered_bytes);
                    }
                }
            }
            Event::ReadError(id) => {
                self.drop_stream(id, ResetCode::InternalError, "TCP read failed")
                    .await;
            }
        }
        Flow::Next
    }

    async fn on_connected(&mut self, id: u32, result: Result<TcpStream, EgressError>) -> Flow {
        self.pending_connects = self.pending_connects.saturating_sub(1);
        let Some(initial_window) = self.opening_windows.remove(&id) else {
            return Flow::Next;
        };
        match result {
            Ok(stream) => {
                let (reader, writer) = stream.into_split();
                let read_tx = self.tx.clone();
                let task = tokio::spawn(read_tcp(id, reader, read_tx));
                self.streams.insert(
                    id,
                    Stream {
                        writer,
                        send_window: initial_window,
                        recv_window: WINDOW,
                        consumed: 0,
                        pending: VecDeque::new(),
                        pending_bytes: 0,
                        read_task: task,
                        write_ended: false,
                        read_ended: false,
                    },
                );
                let opened = Frame::Opened {
                    stream_id: id,
                    initial_window: WINDOW,
                };
                if send(&mut *self.socket, opened).await.is_err() {
                    return Flow::End;
                }
            }
            Err(error) => {
                let code = if error.code == "POLICY_DENIED" {
                    ResetCode::PolicyDenied
                } else {
                    ResetCode::ConnectFailed
                };
                self.reset(id, code, &error.message).await;
            }
        }
        Flow::Next
    }

    /// Bytes read from a stream's TCP socket: relayed now if the window allows, else buffered.
    async fn on_tcp_data(&mut self, id: u32, data: Vec<u8>) -> Flow {
        let Some(stream) = self.streams.get_mut(&id) else {
            return Flow::Next;
        };
        if data.len() as u32 <= stream.send_window && stream.pending.is_empty() {
            stream.send_window -= data.len() as u32;
            if send(
                &mut *self.socket,
                Frame::Data {
                    stream_id: id,
                    data,
                },
            )
            .await
            .is_err()
            {
                return Flow::End;
            }
        } else {
            if self.buffered_bytes + data.len() > MAX_BUFFERED_BYTES
                || stream.pending_bytes + data.len() > MAX_BUFFERED_PER_STREAM
            {
                self.drop_stream(id, ResetCode::LimitExceeded, "buffer limit reached")
                    .await;
                return Flow::Next;
            }
            self.buffered_bytes += data.len();
            stream.pending_bytes += data.len();
            stream.pending.push_back(data);
        }
        Flow::Next
    }
}

async fn read_tcp(id: u32, mut reader: OwnedReadHalf, events: mpsc::Sender<Event>) {
    let mut data = vec![0; OUT_CHUNK];
    loop {
        match reader.read(&mut data).await {
            Ok(0) => {
                let _ = events.send(Event::Eof(id)).await;
                return;
            }
            Ok(n) => {
                if events
                    .send(Event::Data(id, data[..n].to_vec()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Err(_) => {
                let _ = events.send(Event::ReadError(id)).await;
                return;
            }
        }
    }
}

async fn flush_pending(
    socket: &mut dyn BinarySocket,
    id: u32,
    stream: &mut Stream,
    buffered: &mut usize,
) {
    while let Some(data) = stream.pending.front() {
        if data.len() as u32 > stream.send_window {
            break;
        }
        let data = stream
            .pending
            .pop_front()
            .expect("front() returned Some above");
        stream.pending_bytes = stream.pending_bytes.saturating_sub(data.len());
        *buffered = buffered.saturating_sub(data.len());
        stream.send_window -= data.len() as u32;
        if send(
            socket,
            Frame::Data {
                stream_id: id,
                data,
            },
        )
        .await
        .is_err()
        {
            break;
        }
    }
}

fn remove_stream(streams: &mut HashMap<u32, Stream>, id: u32, buffered: &mut usize) {
    if let Some(stream) = streams.remove(&id) {
        *buffered = buffered.saturating_sub(stream.pending_bytes);
        stream.read_task.abort();
    }
}

fn reset(stream_id: u32, code: ResetCode, reason: &str) -> Frame {
    Frame::Reset {
        stream_id,
        code,
        reason: reason.into(),
    }
}

async fn send(socket: &mut dyn BinarySocket, frame: Frame) -> Result<(), String> {
    let bytes = stream_wire::encode(&frame).map_err(|e| e.to_string())?;
    socket.send(bytes).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;

    struct TestSocket {
        incoming: mpsc::Receiver<Vec<u8>>,
        outgoing: mpsc::Sender<Vec<u8>>,
    }

    #[async_trait]
    impl BinarySocket for TestSocket {
        async fn recv(&mut self) -> Option<Result<Vec<u8>, String>> {
            self.incoming.recv().await.map(Ok)
        }
        async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
            self.outgoing
                .send(frame)
                .await
                .map_err(|_| "test receiver closed".into())
        }
        async fn close(&mut self, _code: u16, _reason: &str) {}
    }

    async fn recv_frame(rx: &mut mpsc::Receiver<Vec<u8>>) -> Frame {
        let bytes = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("mux response timed out")
            .expect("mux closed");
        stream_wire::decode(&bytes).unwrap()
    }

    #[tokio::test]
    async fn websocket_frames_open_tcp_and_relay_data_with_flow_control() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = [0; 4096];
            loop {
                let n = socket.read(&mut data).await.unwrap();
                if n == 0 {
                    break;
                }
                socket.write_all(&data[..n]).await.unwrap();
            }
            socket.shutdown().await.unwrap();
        });

        let (to_mux, incoming) = mpsc::channel(16);
        let (outgoing, mut from_mux) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(serve(
            Box::new(TestSocket { incoming, outgoing }),
            Arc::new(Mutex::new(Policy::new(false, []))),
            cancel.clone(),
        ));

        to_mux
            .send(
                stream_wire::encode(&Frame::Open {
                    stream_id: 3,
                    host: "localhost".into(),
                    port,
                    initial_window: 4096,
                })
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            recv_frame(&mut from_mux).await,
            Frame::Opened {
                stream_id: 3,
                initial_window: WINDOW
            }
        );

        to_mux
            .send(
                stream_wire::encode(&Frame::Data {
                    stream_id: 3,
                    data: b"hello".to_vec(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            recv_frame(&mut from_mux).await,
            Frame::Data {
                stream_id: 3,
                data: b"hello".to_vec()
            }
        );

        to_mux
            .send(stream_wire::encode(&Frame::Fin { stream_id: 3 }).unwrap())
            .await
            .unwrap();
        assert_eq!(recv_frame(&mut from_mux).await, Frame::Fin { stream_id: 3 });
        cancel.cancel();
        assert_eq!(task.await.unwrap().code, 4001);
    }

    #[tokio::test]
    async fn metadata_targets_are_rejected_before_connecting() {
        let (to_mux, incoming) = mpsc::channel(4);
        let (outgoing, mut from_mux) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(serve(
            Box::new(TestSocket { incoming, outgoing }),
            Arc::new(Mutex::new(Policy::new(true, []))),
            cancel.clone(),
        ));
        to_mux
            .send(
                stream_wire::encode(&Frame::Open {
                    stream_id: 8,
                    host: "metadata.google.internal".into(),
                    port: 80,
                    initial_window: 4096,
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let response = recv_frame(&mut from_mux).await;
        assert!(matches!(
            response,
            Frame::Reset {
                stream_id: 8,
                code: ResetCode::PolicyDenied,
                ..
            }
        ));
        cancel.cancel();
        task.await.unwrap();
    }
}
