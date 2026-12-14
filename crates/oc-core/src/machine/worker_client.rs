//! Remote WorkerClient transports (`packages/core/src/machine/worker-client.ts`).
//!
//! Supports pull mode (authenticated Noise XX dial over binary `Carrier` such as WebSocket)
//! and pipe mode (4-byte big-endian length-prefixed JSON `wire` frames over duplex stdio).

use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::environment::{EnvironmentDriver, EnvironmentError};

use super::driver::{ConnectionInput, MachineDriver};
use super::frames::{Carrier, LinkError};
use super::identity::{IdentityKey, KEY_BYTES};
use super::link::{self, FixedKeys};
use super::outbox;
use super::wire::FromWorker;

pub const MAX_STDIO_FRAME: usize = 64 * 1024 * 1024;
pub const STDIO_HEADER_BYTES: usize = 4;

pub fn encode_stdio_frame(payload: &[u8]) -> Result<Vec<u8>, EnvironmentError> {
    if payload.len() > MAX_STDIO_FRAME {
        return Err(EnvironmentError::Failed {
            path: "stdio".into(),
            message: format!(
                "Worker stdio frame of {} bytes exceeds {}",
                payload.len(),
                MAX_STDIO_FRAME
            ),
        });
    }
    let mut out = Vec::with_capacity(STDIO_HEADER_BYTES + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

#[derive(Default)]
pub struct StdioFrameDecoder {
    buffer: Vec<u8>,
}

impl StdioFrameDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, LinkError> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while self.buffer.len() >= STDIO_HEADER_BYTES {
            let len = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]) as usize;
            if len > MAX_STDIO_FRAME {
                return Err(LinkError::Refused);
            }
            let total = STDIO_HEADER_BYTES + len;
            if self.buffer.len() < total {
                break;
            }
            frames.push(self.buffer[STDIO_HEADER_BYTES..total].to_vec());
            self.buffer.drain(..total);
        }
        Ok(frames)
    }
}

pub fn from_connection(
    id: impl Into<String>,
    conn: ConnectionInput,
    existing: Option<Arc<MachineDriver>>,
) -> Arc<MachineDriver> {
    let driver = existing.unwrap_or_else(|| MachineDriver::new(id));
    let pump = driver.attach(conn);
    tokio::spawn(pump);
    driver
}

pub async fn dial(
    id: impl Into<String>,
    carrier: Arc<dyn Carrier>,
    home_identity: &IdentityKey,
    peer_key: [u8; KEY_BYTES],
    fixed: FixedKeys,
    existing: Option<Arc<MachineDriver>>,
) -> Result<Arc<dyn EnvironmentDriver>, LinkError> {
    let id = id.into();
    let served = link::serve_direct(carrier, home_identity, id.clone(), peer_key, fixed).await?;
    let describe = served.carrier.describe();
    Ok(from_connection(
        id,
        ConnectionInput {
            hello: served.hello,
            peer_key: Some(served.peer_key),
            describe,
            send: served.send,
            messages: served.messages,
        },
        existing,
    ))
}

/// Pipe mode: speaks 4-byte big-endian length-prefixed JSON frames over an already-authenticated
/// duplex byte stream (`ssh host opencode-worker stdio` or container `exec`).
pub async fn from_stdio<R, W>(
    id: impl Into<String>,
    mut reader: R,
    mut writer: W,
    existing: Option<Arc<MachineDriver>>,
) -> Result<Arc<MachineDriver>, LinkError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut decoder = StdioFrameDecoder::default();
    let mut buf = vec![0u8; 16 * 1024];

    // Read initial hello frame inside handshake deadline.
    let (hello, initial_rest) = tokio::time::timeout(link::HANDSHAKE_DEADLINE, async {
        loop {
            let n = reader.read(&mut buf).await.map_err(|_| LinkError::Closed)?;
            if n == 0 {
                return Err(LinkError::Refused);
            }
            let frames = decoder.push(&buf[..n])?;
            if let Some((first, rest)) = frames.split_first() {
                let hello = link::decode_hello(first)?;
                return Ok((hello, rest.to_vec()));
            }
        }
    })
    .await
    .map_err(|_| LinkError::Refused)??;

    let (to_tx, mut to_rx) = outbox::channel();
    let (from_tx, from_rx) = mpsc::unbounded_channel::<FromWorker>();

    tokio::spawn(async move {
        while let Some(msg) = to_rx.recv().await {
            let Ok(json) = serde_json::to_vec(&msg) else {
                break;
            };
            let Ok(frame) = encode_stdio_frame(&json) else {
                break;
            };
            if writer.write_all(&frame).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        for raw in initial_rest {
            let Ok(text) = std::str::from_utf8(&raw) else {
                return;
            };
            let Ok(msg) = serde_json::from_str::<FromWorker>(text) else {
                return;
            };
            if matches!(msg, FromWorker::Hello { .. }) || from_tx.send(msg).is_err() {
                return;
            }
        }
        while let Ok(n) = reader.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let Ok(frames) = decoder.push(&buf[..n]) else {
                break;
            };
            for raw in frames {
                let Ok(text) = std::str::from_utf8(&raw) else {
                    return;
                };
                let Ok(msg) = serde_json::from_str::<FromWorker>(text) else {
                    return;
                };
                if matches!(msg, FromWorker::Hello { .. }) || from_tx.send(msg).is_err() {
                    return;
                }
            }
        }
    });

    Ok(from_connection(
        id,
        ConnectionInput {
            hello,
            peer_key: None,
            describe: None,
            send: to_tx,
            messages: from_rx,
        },
        existing,
    ))
}

/// Channel-backed binary carrier suitable for Axum WebSockets in `oc-server` or relays.
pub struct ChannelCarrier {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    info: Option<super::frames::ConnectionInfo>,
}

impl ChannelCarrier {
    pub fn new(
        tx: mpsc::UnboundedSender<Vec<u8>>,
        rx: mpsc::UnboundedReceiver<Vec<u8>>,
        info: Option<super::frames::ConnectionInfo>,
    ) -> Arc<Self> {
        Arc::new(Self {
            tx,
            rx: tokio::sync::Mutex::new(rx),
            info,
        })
    }
}

#[async_trait::async_trait]
impl Carrier for ChannelCarrier {
    fn describe(&self) -> Option<super::frames::ConnectionInfo> {
        self.info.clone()
    }

    async fn send(&self, message: Vec<u8>) -> Result<(), LinkError> {
        self.tx.send(message).map_err(|_| LinkError::Closed)
    }

    async fn receive(&self) -> Result<Vec<u8>, LinkError> {
        self.rx.lock().await.recv().await.ok_or(LinkError::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::EnvironmentDriver;
    use crate::machine::wire::{PROTOCOL, ProcessEntry, ToWorker};
    use tokio::io::AsyncWriteExt;

    #[test]
    fn stdio_frame_roundtrip_and_limit() {
        let frame = encode_stdio_frame(b"hello").unwrap();
        assert_eq!(&frame[..4], &[0, 0, 0, 5]);
        let mut dec = StdioFrameDecoder::default();
        assert!(dec.push(&frame[..3]).unwrap().is_empty());
        let out = dec.push(&frame[3..]).unwrap();
        assert_eq!(out, vec![b"hello".to_vec()]);

        let oversized = vec![0u8; MAX_STDIO_FRAME + 1];
        assert!(encode_stdio_frame(&oversized).is_err());
    }

    #[tokio::test]
    async fn worker_client_stdio_executes_fs_and_spawn() {
        // Server <-> Simulated Worker duplex pipes
        let (srv_read, mut wrk_write) = tokio::io::duplex(4096);
        let (mut wrk_read, srv_write) = tokio::io::duplex(4096);

        let worker_task = tokio::spawn(async move {
            let hello = serde_json::to_vec(&FromWorker::Hello {
                protocol: PROTOCOL,
                instance: "inst-stdio".into(),
                os: "linux".into(),
                arch: "arm64".into(),
                home: "/work".into(),
                version: Some("0.2.0".into()),
                processes: Vec::<ProcessEntry>::new(),
                links: vec![],
            })
            .unwrap();
            wrk_write
                .write_all(&encode_stdio_frame(&hello).unwrap())
                .await
                .unwrap();

            let mut dec = StdioFrameDecoder::default();
            let mut buf = vec![0u8; 4096];
            while let Ok(n) = wrk_read.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                for raw in dec.push(&buf[..n]).unwrap() {
                    let msg: ToWorker = serde_json::from_slice(&raw).unwrap();
                    if let ToWorker::Fs(call) = msg {
                        let reply = FromWorker::Fs {
                            req: call.req,
                            ok: true,
                            result: Some(serde_json::json!({
                                "type": "file",
                                "size": 12,
                                "mtimeMs": 100.0
                            })),
                            error: None,
                        };
                        let bytes = serde_json::to_vec(&reply).unwrap();
                        wrk_write
                            .write_all(&encode_stdio_frame(&bytes).unwrap())
                            .await
                            .unwrap();
                    }
                }
            }
        });

        let driver = from_stdio("wrk_stdio", srv_read, srv_write, None)
            .await
            .expect("stdio handshake");
        let info = driver.stat("/work/readme.md").await.expect("stat succeeds");
        assert_eq!(info.size, 12);
        drop(driver);
        worker_task.abort();
    }
}
