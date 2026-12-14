//! WebSocket framing: opcodes, frame encoding, the inbound [`Reader`] and the outbound writer.

use super::deflate::{Compressor, Decompressor, InflateError};
use super::{BoxIo, DeflateParams, MAX_PAYLOAD, MIN_COMPRESS_SIZE};
use std::io;
use tokio::io::AsyncWriteExt;

pub const OP_CONTINUATION: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// A masked client frame.
pub fn encode_frame(opcode: u8, rsv1: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | if rsv1 { 0x40 } else { 0 } | opcode);
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | len as u8);
    } else if len < 65536 {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = rand::random::<[u8; 4]>();
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// What the reader hands back.
#[derive(Debug, PartialEq)]
pub enum Inbound {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    /// A close frame: code (1005 without one) and reason.
    Close(u16, String),
}

/// A protocol error (Bun's `ErrorCode` text) and the close code sent to the peer, if any.
#[derive(Debug, PartialEq)]
pub struct ProtocolError {
    pub message: &'static str,
    pub close_code: Option<u16>,
}

pub(super) const fn protocol(message: &'static str, close_code: Option<u16>) -> ProtocolError {
    ProtocolError {
        message,
        close_code,
    }
}

/// Incremental frame decoding over a byte buffer.
pub struct Reader {
    pub buf: Vec<u8>,
    deflate: Option<Decompressor>,
    message: Option<(u8, bool, Vec<u8>)>,
}

impl Reader {
    pub fn new(leftover: Vec<u8>, deflate: Option<DeflateParams>) -> Self {
        Self {
            buf: leftover,
            deflate: deflate.map(Decompressor::new),
            message: None,
        }
    }

    /// The next complete message or control frame in the buffer (`Ok(None)`: more bytes needed).
    pub fn next_message(&mut self) -> Result<Option<Inbound>, ProtocolError> {
        loop {
            let Some((fin, rsv1, rsv23, opcode, payload, used)) = self.frame()? else {
                return Ok(None);
            };
            self.buf.drain(..used);
            if rsv23 {
                return Err(protocol(
                    "Protocol error - RSV2 and RSV3 must be clear",
                    Some(1002),
                ));
            }
            let data = matches!(opcode, OP_TEXT | OP_BINARY);
            if rsv1 && (!data || self.deflate.is_none()) {
                return Err(protocol("Protocol error - RSV1 must be clear", Some(1002)));
            }
            match opcode {
                OP_CLOSE | OP_PING | OP_PONG => {
                    if !fin {
                        return Err(protocol(
                            "Protocol error - control frame is fragmented",
                            Some(1002),
                        ));
                    }
                    match opcode {
                        OP_PING => return Ok(Some(Inbound::Ping(payload))),
                        OP_PONG => continue,
                        _ => {
                            if payload.len() == 1 {
                                return Err(protocol(
                                    "Protocol error - invalid close code",
                                    Some(1002),
                                ));
                            }
                            if payload.is_empty() {
                                return Ok(Some(Inbound::Close(1005, String::new())));
                            }
                            let code = u16::from_be_bytes([payload[0], payload[1]]);
                            if !valid_close_code(code) {
                                return Err(protocol(
                                    "Protocol error - invalid close code",
                                    Some(1002),
                                ));
                            }
                            let Ok(reason) = String::from_utf8(payload[2..].to_vec()) else {
                                return Err(protocol("Server sent invalid UTF8", Some(1007)));
                            };
                            return Ok(Some(Inbound::Close(code, reason)));
                        }
                    }
                }
                OP_TEXT | OP_BINARY => {
                    if self.message.is_some() {
                        return Err(protocol("Protocol error - unexpected opcode", Some(1002)));
                    }
                    self.message = Some((opcode, rsv1, payload));
                }
                OP_CONTINUATION => {
                    let Some((_, _, buffered)) = self.message.as_mut() else {
                        return Err(protocol("Protocol error - unexpected opcode", Some(1002)));
                    };
                    buffered.extend_from_slice(&payload);
                }
                _ => {
                    return Err(protocol(
                        "Protocol error - unsupported control frame",
                        Some(1002),
                    ));
                }
            }
            if self
                .message
                .as_ref()
                .is_some_and(|(_, _, b)| b.len() > MAX_PAYLOAD)
            {
                return Err(protocol("Message too big", Some(1009)));
            }
            if !fin {
                continue;
            }
            let (opcode, compressed, payload) = self.message.take().unwrap_or_default();
            let payload = if compressed {
                let deflate = self
                    .deflate
                    .as_mut()
                    .ok_or(protocol("Protocol error - RSV1 must be clear", Some(1002)))?;
                match deflate.decompress(&payload, MAX_PAYLOAD) {
                    Ok(out) => out,
                    Err(InflateError::TooLarge) => {
                        return Err(protocol("Message too big", Some(1009)));
                    }
                    Err(InflateError::Invalid) => {
                        return Err(protocol("Invalid compressed data", Some(1007)));
                    }
                }
            } else {
                payload
            };
            return Ok(Some(if opcode == OP_TEXT {
                Inbound::Text(
                    String::from_utf8(payload)
                        .map_err(|_| protocol("Server sent invalid UTF8", Some(1007)))?,
                )
            } else {
                Inbound::Binary(payload)
            }));
        }
    }

    // reason: one-off nested type used once; a named alias would not clarify it.
    #[allow(clippy::type_complexity)]
    fn frame(&self) -> Result<Option<(bool, bool, bool, u8, Vec<u8>, usize)>, ProtocolError> {
        let b = &self.buf;
        if b.len() < 2 {
            return Ok(None);
        }
        let (fin, rsv1, rsv23, opcode) = (
            b[0] & 0x80 != 0,
            b[0] & 0x40 != 0,
            b[0] & 0x30 != 0,
            b[0] & 0x0F,
        );
        if b[1] & 0x80 != 0 {
            return Err(protocol(
                "Protocol error - unexpected mask from server",
                Some(1002),
            ));
        }
        let (len, header) = match b[1] & 0x7F {
            126 => {
                if b.len() < 4 {
                    return Ok(None);
                }
                (u16::from_be_bytes([b[2], b[3]]) as u64, 4)
            }
            127 => {
                if b.len() < 10 {
                    return Ok(None);
                }
                let len = u64::from_be_bytes(b[2..10].try_into().unwrap_or_default());
                if len > (1 << 53) - 1 {
                    return Err(protocol("Payload length over 2^53 - 1", Some(1009)));
                }
                (len, 10)
            }
            n => (n as u64, 2),
        };
        if opcode >= 8 && len > 125 {
            return Err(protocol(
                "Protocol error - invalid control frame",
                Some(1002),
            ));
        }
        let buffered = self.message.as_ref().map_or(0, |(_, _, p)| p.len()) as u64;
        if buffered + len > MAX_PAYLOAD as u64 {
            return Err(protocol("Message too big", Some(1009)));
        }
        let total = header + len as usize;
        if b.len() < total {
            return Ok(None);
        }
        Ok(Some((
            fin,
            rsv1,
            rsv23,
            opcode,
            b[header..total].to_vec(),
            total,
        )))
    }
}

/// Close codes a peer may send (RFC 6455 §7.4, as npm `ws` checks them).
fn valid_close_code(code: u16) -> bool {
    (1000..=1014).contains(&code) && !(1004..=1006).contains(&code) || (3000..=4999).contains(&code)
}

/// The sending half: frames (compressed when negotiated and large enough) written in order.
pub(crate) struct Writer {
    pub(crate) io: tokio::io::WriteHalf<BoxIo>,
    pub(crate) deflate: Option<Compressor>,
}

impl Writer {
    pub async fn text(&mut self, text: &str) -> io::Result<()> {
        let frame = match &mut self.deflate {
            Some(deflate) if text.len() >= MIN_COMPRESS_SIZE => {
                match deflate.compress(text.as_bytes()) {
                    Ok(compressed) => encode_frame(OP_TEXT, true, &compressed),
                    Err(_) => encode_frame(OP_TEXT, false, text.as_bytes()),
                }
            }
            _ => encode_frame(OP_TEXT, false, text.as_bytes()),
        };
        self.io.write_all(&frame).await?;
        self.io.flush().await
    }

    pub async fn control(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        self.io
            .write_all(&encode_frame(opcode, false, payload))
            .await?;
        self.io.flush().await
    }
}
