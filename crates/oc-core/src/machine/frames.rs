//! Length-bounded Noise transport framing (`packages/core/src/machine/frames.ts`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::noise::{self, CipherHalf, Transport};

pub const MAX_ENCRYPTED_FRAME: usize = 65_535;
pub const TAG_LEN: usize = 16;
pub const HEADER_LEN: usize = 1;
pub const MAX_PLAINTEXT_FRAME: usize = MAX_ENCRYPTED_FRAME - TAG_LEN;
pub const MAX_PIECE: usize = MAX_PLAINTEXT_FRAME - HEADER_LEN;
pub const MAX_MESSAGE: usize = 160 * 1024 * 1024;
pub const REKEY_INTERVAL: u64 = 1 << 20;

const FLAG_FINAL: u8 = 0x00;
const FLAG_CONTINUE: u8 = 0x01;

fn accumulated_len(current: usize, added: usize, limit: usize) -> Option<usize> {
    current.checked_add(added).filter(|length| *length <= limit)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub kind: ConnectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<ConnectionPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionKind {
    Websocket,
    Iroh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionPath {
    Direct,
    Relayed,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LinkError {
    #[error("The link carrier closed")]
    Closed,
    #[error("The link was refused.")]
    Refused,
}

#[async_trait]
pub trait Carrier: Send + Sync {
    fn describe(&self) -> Option<ConnectionInfo> {
        None
    }

    async fn send(&self, message: Vec<u8>) -> Result<(), LinkError>;
    async fn receive(&self) -> Result<Vec<u8>, LinkError>;
}

pub struct RekeyCipherHalf {
    half: CipherHalf,
    interval: u64,
    count: u64,
}

impl RekeyCipherHalf {
    pub fn new(half: CipherHalf, interval: u64) -> Self {
        Self {
            half,
            interval: interval.max(1),
            count: 0,
        }
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, LinkError> {
        let ct = self
            .half
            .encrypt(plaintext)
            .map_err(|_| LinkError::Refused)?;
        self.count += 1;
        if self.count.is_multiple_of(self.interval) {
            self.half.rekey();
        }
        Ok(ct)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, LinkError> {
        let pt = self
            .half
            .decrypt(ciphertext)
            .map_err(|_| LinkError::Refused)?;
        self.count += 1;
        if self.count.is_multiple_of(self.interval) {
            self.half.rekey();
        }
        Ok(pt)
    }
}

pub struct RekeyTransport {
    pub send: RekeyCipherHalf,
    pub receive: RekeyCipherHalf,
}

impl RekeyTransport {
    pub fn new(transport: Transport, interval: u64) -> Self {
        Self {
            send: RekeyCipherHalf::new(transport.send, interval),
            receive: RekeyCipherHalf::new(transport.receive, interval),
        }
    }
}

fn split_pieces(message: &[u8]) -> Vec<Vec<u8>> {
    if message.is_empty() {
        return vec![vec![FLAG_FINAL]];
    }
    let total = message.len();
    let mut pieces = Vec::with_capacity(total.div_ceil(MAX_PIECE));
    let mut offset = 0;
    while offset < total {
        let end = (offset + MAX_PIECE).min(total);
        let flag = if end == total {
            FLAG_FINAL
        } else {
            FLAG_CONTINUE
        };
        let mut buf = Vec::with_capacity(1 + (end - offset));
        buf.push(flag);
        buf.extend_from_slice(&message[offset..end]);
        pieces.push(buf);
        offset = end;
    }
    pieces
}

pub async fn write_frame(
    carrier: &dyn Carrier,
    send: &mut RekeyCipherHalf,
    message: &[u8],
) -> Result<(), LinkError> {
    if message.len() > MAX_MESSAGE {
        return Err(LinkError::Refused);
    }
    for piece in split_pieces(message) {
        let encrypted = send.encrypt(&piece)?;
        carrier.send(encrypted).await?;
    }
    Ok(())
}

pub async fn read_frame(
    carrier: &dyn Carrier,
    receive: &mut RekeyCipherHalf,
) -> Result<Vec<u8>, LinkError> {
    read_frame_limited(carrier, receive, MAX_MESSAGE).await
}

async fn read_frame_limited(
    carrier: &dyn Carrier,
    receive: &mut RekeyCipherHalf,
    limit: usize,
) -> Result<Vec<u8>, LinkError> {
    let mut message = Vec::new();
    loop {
        let ciphertext = carrier.receive().await?;
        if ciphertext.len() > MAX_ENCRYPTED_FRAME {
            return Err(LinkError::Refused);
        }
        let piece = receive.decrypt(&ciphertext)?;
        if piece.is_empty() {
            return Err(LinkError::Refused);
        }
        let flag = piece[0];
        if flag != FLAG_FINAL && flag != FLAG_CONTINUE {
            return Err(LinkError::Refused);
        }
        let payload = &piece[1..];
        if flag == FLAG_CONTINUE && payload.len() != MAX_PIECE {
            return Err(LinkError::Refused);
        }
        let next_len =
            accumulated_len(message.len(), payload.len(), limit).ok_or(LinkError::Refused)?;
        message
            .try_reserve(next_len - message.len())
            .map_err(|_| LinkError::Refused)?;
        message.extend_from_slice(payload);
        if flag == FLAG_FINAL {
            return Ok(message);
        }
    }
}

/// Convert `noise::Failure` into `LinkError::Refused` cleanly.
impl From<noise::Failure> for LinkError {
    fn from(_: noise::Failure) -> Self {
        LinkError::Refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::noise::{Handshake, KeyPair};
    use std::collections::VecDeque;
    use tokio::sync::Mutex;

    struct QueueCarrier {
        tx: Mutex<VecDeque<Vec<u8>>>,
    }

    impl QueueCarrier {
        fn new() -> Self {
            Self {
                tx: Mutex::new(VecDeque::new()),
            }
        }
    }

    #[async_trait]
    impl Carrier for QueueCarrier {
        async fn send(&self, message: Vec<u8>) -> Result<(), LinkError> {
            self.tx.lock().await.push_back(message);
            Ok(())
        }

        async fn receive(&self) -> Result<Vec<u8>, LinkError> {
            self.tx.lock().await.pop_front().ok_or(LinkError::Closed)
        }
    }

    #[tokio::test]
    async fn frame_split_reassemble_and_rekey() {
        let si = KeyPair::generate();
        let sr = KeyPair::generate();
        let mut init = Handshake::new(true, b"p", si, None);
        let mut resp = Handshake::new(false, b"p", sr, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(&[]).unwrap();
        init.read(&m2).unwrap();
        let m3 = init.write(&[]).unwrap();
        resp.read(&m3).unwrap();

        let mut rt_i = RekeyTransport::new(init.split().unwrap(), 2);
        let mut rt_r = RekeyTransport::new(resp.split().unwrap(), 2);

        let carrier = QueueCarrier::new();
        // Multi-piece message (> MAX_PIECE) exercises 0x00 + 0x01 AND rekeying every 2 frames.
        let payload = vec![0xAB; MAX_PIECE * 2 + 123];
        write_frame(&carrier, &mut rt_i.send, &payload)
            .await
            .unwrap();
        assert_eq!(carrier.tx.lock().await.len(), 3);
        let got = read_frame(&carrier, &mut rt_r.receive).await.unwrap();
        assert_eq!(got, payload);

        // Empty message uses a single 0x01 piece and rekeys again on frame 4.
        write_frame(&carrier, &mut rt_i.send, &[]).await.unwrap();
        let got_empty = read_frame(&carrier, &mut rt_r.receive).await.unwrap();
        assert!(got_empty.is_empty());
    }

    #[tokio::test]
    async fn wire_tags_match_opencode_and_continuations_are_full_sized() {
        let si = KeyPair::generate();
        let sr = KeyPair::generate();
        let mut init = Handshake::new(true, b"p", si, None);
        let mut resp = Handshake::new(false, b"p", sr, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(&[]).unwrap();
        init.read(&m2).unwrap();
        let m3 = init.write(&[]).unwrap();
        resp.read(&m3).unwrap();

        let mut sender = RekeyTransport::new(init.split().unwrap(), 8);
        let mut receiver = RekeyTransport::new(resp.split().unwrap(), 8);
        let carrier = QueueCarrier::new();
        write_frame(&carrier, &mut sender.send, &vec![0xAB; MAX_PIECE + 1])
            .await
            .unwrap();

        let first = receiver
            .receive
            .decrypt(&carrier.receive().await.unwrap())
            .unwrap();
        let last = receiver
            .receive
            .decrypt(&carrier.receive().await.unwrap())
            .unwrap();
        assert_eq!(first[0], FLAG_CONTINUE);
        assert_eq!(first.len(), MAX_PLAINTEXT_FRAME);
        assert_eq!(last[0], FLAG_FINAL);
        assert_eq!(&last[1..], &[0xAB]);
    }

    #[tokio::test]
    async fn refuses_oversized_encrypted_frames_before_decrypting() {
        let si = KeyPair::generate();
        let sr = KeyPair::generate();
        let mut init = Handshake::new(true, b"p", si, None);
        let mut resp = Handshake::new(false, b"p", sr, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(&[]).unwrap();
        init.read(&m2).unwrap();
        let m3 = init.write(&[]).unwrap();
        resp.read(&m3).unwrap();

        let mut sender = RekeyTransport::new(init.split().unwrap(), 8);
        let mut receiver = RekeyTransport::new(resp.split().unwrap(), 8);
        let carrier = QueueCarrier::new();
        carrier
            .tx
            .lock()
            .await
            .push_back(vec![0; MAX_ENCRYPTED_FRAME + 1]);
        let valid = sender.send.encrypt(&[FLAG_FINAL, 0x42]).unwrap();
        carrier.tx.lock().await.push_back(valid);

        assert_eq!(
            read_frame(&carrier, &mut receiver.receive).await,
            Err(LinkError::Refused)
        );
        // The rejected carrier frame must not consume or poison the Noise receive nonce.
        assert_eq!(
            read_frame(&carrier, &mut receiver.receive).await,
            Ok(vec![0x42])
        );
    }

    #[tokio::test]
    async fn refuses_short_continuations_and_disconnects_during_reassembly() {
        let si = KeyPair::generate();
        let sr = KeyPair::generate();
        let mut init = Handshake::new(true, b"p", si, None);
        let mut resp = Handshake::new(false, b"p", sr, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(&[]).unwrap();
        init.read(&m2).unwrap();
        let m3 = init.write(&[]).unwrap();
        resp.read(&m3).unwrap();

        let mut sender = RekeyTransport::new(init.split().unwrap(), 8);
        let mut receiver = RekeyTransport::new(resp.split().unwrap(), 8);
        let carrier = QueueCarrier::new();
        let short = sender.send.encrypt(&[FLAG_CONTINUE, 0xAB]).unwrap();
        carrier.tx.lock().await.push_back(short);
        assert_eq!(
            read_frame(&carrier, &mut receiver.receive).await,
            Err(LinkError::Refused)
        );

        let oversized = sender.send.encrypt(&[FLAG_FINAL, 1, 2, 3]).unwrap();
        carrier.tx.lock().await.push_back(oversized);
        assert_eq!(
            read_frame_limited(&carrier, &mut receiver.receive, 2).await,
            Err(LinkError::Refused)
        );

        let full = sender
            .send
            .encrypt(
                &[FLAG_CONTINUE]
                    .into_iter()
                    .chain(std::iter::repeat_n(0xAB, MAX_PIECE))
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        carrier.tx.lock().await.push_back(full);
        assert_eq!(
            read_frame(&carrier, &mut receiver.receive).await,
            Err(LinkError::Closed)
        );
    }

    #[tokio::test]
    async fn refuses_outgoing_messages_over_the_upstream_limit_before_sending() {
        let si = KeyPair::generate();
        let sr = KeyPair::generate();
        let mut init = Handshake::new(true, b"p", si, None);
        let mut resp = Handshake::new(false, b"p", sr, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(&[]).unwrap();
        init.read(&m2).unwrap();
        let m3 = init.write(&[]).unwrap();
        resp.read(&m3).unwrap();

        let mut sender = RekeyTransport::new(init.split().unwrap(), 8);
        let carrier = QueueCarrier::new();
        assert_eq!(
            write_frame(&carrier, &mut sender.send, &vec![0; MAX_MESSAGE + 1]).await,
            Err(LinkError::Refused)
        );
        assert!(carrier.tx.lock().await.is_empty());
    }

    #[test]
    fn accumulated_message_size_is_checked_at_the_limit_and_for_overflow() {
        assert_eq!(
            accumulated_len(MAX_MESSAGE - 1, 1, MAX_MESSAGE),
            Some(MAX_MESSAGE)
        );
        assert_eq!(accumulated_len(MAX_MESSAGE, 1, MAX_MESSAGE), None);
        assert_eq!(accumulated_len(usize::MAX, 1, MAX_MESSAGE), None);
    }
}
