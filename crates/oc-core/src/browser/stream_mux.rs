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

/// Runs one attachment's stream session until either WebSocket endpoint closes.
pub async fn serve(
    mut socket: Box<dyn BinarySocket>,
    policy: Arc<Mutex<Policy>>,
    cancel: CancellationToken,
) -> CloseInfo {
    let (tx, mut events) = mpsc::channel::<Event>(EVENT_QUEUE);
    let mut streams: HashMap<u32, Stream> = HashMap::new();
    let mut opening_windows: HashMap<u32, u32> = HashMap::new();
    let mut pending_connects = 0usize;
    let mut buffered_bytes = 0usize;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                for (_, stream) in streams.drain() { stream.read_task.abort(); }
                socket.close(4001, "attachment closed").await;
                return CloseInfo { code: 4001, reason: "attachment closed".into() };
            }
            incoming = socket.recv() => {
                let Some(incoming) = incoming else { break };
                let raw = match incoming {
                    Ok(raw) => raw,
                    Err(_) => {
                        let _ = send(&mut *socket, Frame::GoAway { code: ResetCode::ProtocolError, reason: "binary frames required".into() }).await;
                        socket.close(1003, "binary frames required").await;
                        return CloseInfo { code: 1003, reason: "binary frames required".into() };
                    }
                };
                let frame = match stream_wire::decode(&raw) {
                    Ok(frame) => frame,
                    Err(_) => {
                        let _ = send(&mut *socket, Frame::GoAway { code: ResetCode::ProtocolError, reason: "invalid frame".into() }).await;
                        socket.close(1002, "invalid frame").await;
                        return CloseInfo { code: 1002, reason: "invalid frame".into() };
                    }
                };
                match frame {
                    Frame::Open { stream_id, host, port, initial_window } => {
                        if streams.contains_key(&stream_id) {
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "duplicate stream ID")).await;
                            continue;
                        }
                        if streams.len() + pending_connects >= MAX_STREAMS || pending_connects >= MAX_PENDING_CONNECTS {
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::LimitExceeded, "stream limit reached")).await;
                            continue;
                        }
                        pending_connects += 1;
                        opening_windows.insert(stream_id, initial_window);
                        let tx = tx.clone();
                        let policy = policy.clone();
                        tokio::spawn(async move {
                            let policy = policy.lock().await.clone();
                            let result = policy.connect(&Target { host, port }).await;
                            let _ = tx.send(Event::Connected(stream_id, result)).await;
                        });
                    }
                    Frame::Data { stream_id, data } => {
                        let Some(stream) = streams.get_mut(&stream_id) else {
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "unknown stream")).await;
                            continue;
                        };
                        if data.len() as u32 > stream.recv_window || stream.write_ended {
                            remove_stream(&mut streams, stream_id, &mut buffered_bytes);
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "receive window exceeded")).await;
                            continue;
                        }
                        stream.recv_window -= data.len() as u32;
                        if stream.writer.write_all(&data).await.is_err() {
                            remove_stream(&mut streams, stream_id, &mut buffered_bytes);
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::InternalError, "TCP write failed")).await;
                            continue;
                        }
                        stream.consumed = stream.consumed.saturating_add(data.len() as u32);
                        if stream.consumed >= CREDIT_BATCH || stream.recv_window == 0 {
                            let delta = stream.consumed;
                            stream.consumed = 0;
                            stream.recv_window = stream.recv_window.saturating_add(delta).min(stream_wire::MAX_STREAM_WINDOW_BYTES);
                            let _ = send(&mut *socket, Frame::WindowUpdate { stream_id, delta }).await;
                        }
                    }
                    Frame::WindowUpdate { stream_id, delta } => {
                        let Some(stream) = streams.get_mut(&stream_id) else {
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "unknown stream")).await;
                            continue;
                        };
                        if stream.send_window.saturating_add(delta) > stream_wire::MAX_STREAM_WINDOW_BYTES {
                            remove_stream(&mut streams, stream_id, &mut buffered_bytes);
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "send window overflow")).await;
                            continue;
                        }
                        stream.send_window += delta;
                        flush_pending(&mut *socket, stream_id, stream, &mut buffered_bytes).await;
                    }
                    Frame::Fin { stream_id } => {
                        if let Some(stream) = streams.get_mut(&stream_id) {
                            if !stream.write_ended {
                                stream.write_ended = true;
                                let _ = stream.writer.shutdown().await;
                            }
                            if stream.read_ended { remove_stream(&mut streams, stream_id, &mut buffered_bytes); }
                        } else {
                            let _ = send(&mut *socket, reset(stream_id, ResetCode::ProtocolError, "unknown stream")).await;
                        }
                    }
                    Frame::Reset { stream_id, .. } => {
                        opening_windows.remove(&stream_id);
                        remove_stream(&mut streams, stream_id, &mut buffered_bytes);
                    }
                    Frame::Ping { token } => { let _ = send(&mut *socket, Frame::Pong { token }).await; }
                    Frame::Pong { .. } => {}
                    Frame::GoAway { code, reason } => {
                        for (_, stream) in streams.drain() { stream.read_task.abort(); }
                        socket.close(1000, "peer sent GOAWAY").await;
                        let _ = reason;
                        return CloseInfo { code: code as u16, reason: "peer sent GOAWAY".into() };
                    }
                    Frame::Opened { .. } => {
                        let _ = send(&mut *socket, Frame::GoAway { code: ResetCode::ProtocolError, reason: "client sent OPENED".into() }).await;
                        socket.close(1002, "client sent OPENED").await;
                        return CloseInfo { code: 1002, reason: "client sent OPENED".into() };
                    }
                }
            }
            event = events.recv() => {
                let Some(event) = event else { continue };
                match event {
                    Event::Connected(id, result) => {
                        pending_connects = pending_connects.saturating_sub(1);
                        let Some(initial_window) = opening_windows.remove(&id) else { continue };
                        match result {
                            Ok(stream) => {
                                let (reader, writer) = stream.into_split();
                                let read_tx = tx.clone();
                                let task = tokio::spawn(read_tcp(id, reader, read_tx));
                                streams.insert(id, Stream {
                                    writer,
                                    send_window: initial_window,
                                    recv_window: WINDOW,
                                    consumed: 0,
                                    pending: VecDeque::new(),
                                    pending_bytes: 0,
                                    read_task: task,
                                    write_ended: false,
                                    read_ended: false,
                                });
                                if send(&mut *socket, Frame::Opened { stream_id: id, initial_window: WINDOW }).await.is_err() { break; }
                            }
                            Err(error) => {
                                let code = if error.code == "POLICY_DENIED" { ResetCode::PolicyDenied } else { ResetCode::ConnectFailed };
                                let _ = send(&mut *socket, reset(id, code, &error.message)).await;
                            }
                        }
                    }
                    Event::Data(id, data) => {
                        let Some(stream) = streams.get_mut(&id) else { continue };
                        if data.len() as u32 <= stream.send_window && stream.pending.is_empty() {
                            stream.send_window -= data.len() as u32;
                            if send(&mut *socket, Frame::Data { stream_id: id, data }).await.is_err() { break; }
                        } else {
                            if buffered_bytes + data.len() > MAX_BUFFERED_BYTES || stream.pending_bytes + data.len() > MAX_BUFFERED_PER_STREAM {
                                remove_stream(&mut streams, id, &mut buffered_bytes);
                                let _ = send(&mut *socket, reset(id, ResetCode::LimitExceeded, "buffer limit reached")).await;
                                continue;
                            }
                            buffered_bytes += data.len();
                            stream.pending_bytes += data.len();
                            stream.pending.push_back(data);
                        }
                    }
                    Event::Eof(id) => {
                        if let Some(stream) = streams.get_mut(&id) {
                            stream.read_ended = true;
                            let _ = send(&mut *socket, Frame::Fin { stream_id: id }).await;
                            if stream.write_ended { remove_stream(&mut streams, id, &mut buffered_bytes); }
                        }
                    }
                    Event::ReadError(id) => {
                        remove_stream(&mut streams, id, &mut buffered_bytes);
                        let _ = send(&mut *socket, reset(id, ResetCode::InternalError, "TCP read failed")).await;
                    }
                }
            }
        }
    }
    for (_, stream) in streams.drain() {
        stream.read_task.abort();
    }
    CloseInfo {
        code: 1000,
        reason: "peer closed".into(),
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
        let data = stream.pending.pop_front().unwrap();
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
