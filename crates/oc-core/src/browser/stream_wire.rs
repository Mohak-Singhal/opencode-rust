//! Binary framing for browser stream tunnels (protocol `tunnel.ws.v1`).
//!
//! Frames use a fixed 10-byte network-order header: version, type, stream ID, payload length.
//! This module validates framing only; the stream multiplexer owns flow control and sockets.

pub const VERSION: u8 = 1;
pub const HEADER_BYTES: usize = 10;
pub const DATA_CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 64 * 1024;
pub const MAX_WS_FRAME_BYTES: usize = MAX_FRAME_PAYLOAD_BYTES + HEADER_BYTES + 1024;
pub const DEFAULT_STREAM_WINDOW_BYTES: u32 = 1536 * 1024;
pub const MAX_STREAM_WINDOW_BYTES: u32 = 4 * 1024 * 1024;
pub const MAX_HOST_BYTES: usize = 253;
pub const MAX_REASON_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Open = 0x01,
    Opened = 0x02,
    Data = 0x03,
    WindowUpdate = 0x04,
    Fin = 0x05,
    Reset = 0x06,
    Ping = 0x07,
    Pong = 0x08,
    GoAway = 0x09,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum ResetCode {
    Cancelled = 0,
    ConnectFailed = 1,
    PolicyDenied = 2,
    LimitExceeded = 3,
    ProtocolError = 4,
    AttachmentClosed = 5,
    InternalError = 6,
}

impl ResetCode {
    fn decode(value: u16) -> Self {
        match value {
            0 => Self::Cancelled,
            1 => Self::ConnectFailed,
            2 => Self::PolicyDenied,
            3 => Self::LimitExceeded,
            4 => Self::ProtocolError,
            5 => Self::AttachmentClosed,
            _ => Self::InternalError,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Open {
        stream_id: u32,
        host: String,
        port: u16,
        initial_window: u32,
    },
    Opened {
        stream_id: u32,
        initial_window: u32,
    },
    Data {
        stream_id: u32,
        data: Vec<u8>,
    },
    WindowUpdate {
        stream_id: u32,
        delta: u32,
    },
    Fin {
        stream_id: u32,
    },
    Reset {
        stream_id: u32,
        code: ResetCode,
        reason: String,
    },
    Ping {
        token: [u8; 8],
    },
    Pong {
        token: [u8; 8],
    },
    GoAway {
        code: ResetCode,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireError(pub String);

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WireError {}

pub fn encode(frame: &Frame) -> Result<Vec<u8>, WireError> {
    let (kind, stream, payload) = match frame {
        Frame::Open {
            stream_id,
            host,
            port,
            initial_window,
        } => {
            valid_stream(*stream_id)?;
            valid_port(*port)?;
            valid_window(*initial_window)?;
            let host_bytes = host.as_bytes();
            if host_bytes.is_empty() || host_bytes.len() > MAX_HOST_BYTES || !valid_host(host) {
                return Err(WireError(format!("Invalid OPEN host: {host}")));
            }
            let mut payload = Vec::with_capacity(6 + host_bytes.len());
            payload.extend_from_slice(&port.to_be_bytes());
            payload.extend_from_slice(&initial_window.to_be_bytes());
            payload.extend_from_slice(host_bytes);
            (FrameType::Open, *stream_id, payload)
        }
        Frame::Opened {
            stream_id,
            initial_window,
        } => {
            valid_stream(*stream_id)?;
            valid_window(*initial_window)?;
            (
                FrameType::Opened,
                *stream_id,
                initial_window.to_be_bytes().to_vec(),
            )
        }
        Frame::Data { stream_id, data } => {
            valid_stream(*stream_id)?;
            if data.is_empty() || data.len() > MAX_FRAME_PAYLOAD_BYTES {
                return Err(WireError(format!("Invalid DATA length: {}", data.len())));
            }
            (FrameType::Data, *stream_id, data.clone())
        }
        Frame::WindowUpdate { stream_id, delta } => {
            valid_stream(*stream_id)?;
            valid_window(*delta)?;
            (
                FrameType::WindowUpdate,
                *stream_id,
                delta.to_be_bytes().to_vec(),
            )
        }
        Frame::Fin { stream_id } => {
            valid_stream(*stream_id)?;
            (FrameType::Fin, *stream_id, vec![])
        }
        Frame::Reset {
            stream_id,
            code,
            reason,
        } => {
            valid_stream(*stream_id)?;
            let mut payload = (*code as u16).to_be_bytes().to_vec();
            payload.extend(truncate_utf8(reason, MAX_REASON_BYTES));
            (FrameType::Reset, *stream_id, payload)
        }
        Frame::Ping { token } => (FrameType::Ping, 0, token.to_vec()),
        Frame::Pong { token } => (FrameType::Pong, 0, token.to_vec()),
        Frame::GoAway { code, reason } => {
            let mut payload = (*code as u16).to_be_bytes().to_vec();
            payload.extend(truncate_utf8(reason, MAX_REASON_BYTES));
            (FrameType::GoAway, 0, payload)
        }
    };
    if payload.len() > MAX_FRAME_PAYLOAD_BYTES {
        return Err(WireError(format!(
            "Frame payload exceeds limit: {}",
            payload.len()
        )));
    }
    let mut out = vec![0; HEADER_BYTES + payload.len()];
    out[0] = VERSION;
    out[1] = kind as u8;
    out[2..6].copy_from_slice(&stream.to_be_bytes());
    out[6..10].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    out[HEADER_BYTES..].copy_from_slice(&payload);
    Ok(out)
}

pub fn decode(raw: &[u8]) -> Result<Frame, WireError> {
    if raw.len() < HEADER_BYTES {
        return Err(WireError(format!("Frame too short: {} bytes.", raw.len())));
    }
    if raw[0] != VERSION {
        return Err(WireError(format!(
            "Unsupported stream protocol version: {}.",
            raw[0]
        )));
    }
    let kind = raw[1];
    let stream = u32::from_be_bytes(raw[2..6].try_into().expect("fixed slice"));
    let len = u32::from_be_bytes(raw[6..10].try_into().expect("fixed slice")) as usize;
    if len > MAX_FRAME_PAYLOAD_BYTES {
        return Err(WireError(format!(
            "Frame payload exceeds limit: {len} bytes."
        )));
    }
    if raw.len() != HEADER_BYTES + len {
        return Err(WireError(format!(
            "Frame length mismatch: header declares {len}, actual {}.",
            raw.len() - HEADER_BYTES
        )));
    }
    let p = &raw[HEADER_BYTES..];
    match kind {
        0x01 => {
            valid_stream(stream)?;
            if !(7..=6 + MAX_HOST_BYTES).contains(&len) {
                return Err(WireError(format!("Invalid OPEN payload length: {len}.")));
            }
            let port = u16::from_be_bytes(p[..2].try_into().expect("len checked to be at least 7"));
            let initial_window =
                u32::from_be_bytes(p[2..6].try_into().expect("len checked to be at least 7"));
            valid_port(port)?;
            valid_window(initial_window)?;
            let host = std::str::from_utf8(&p[6..])
                .map_err(|_| WireError("Invalid OPEN target host.".into()))?
                .to_owned();
            if host.len() > MAX_HOST_BYTES || !valid_host(&host) {
                return Err(WireError("Invalid OPEN target host.".into()));
            }
            Ok(Frame::Open {
                stream_id: stream,
                host,
                port,
                initial_window,
            })
        }
        0x02 => {
            valid_stream(stream)?;
            if len != 4 {
                return Err(WireError(format!("Invalid OPENED payload length: {len}.")));
            }
            let initial_window = u32::from_be_bytes(p.try_into().expect("len checked to be 4"));
            valid_window(initial_window)?;
            Ok(Frame::Opened {
                stream_id: stream,
                initial_window,
            })
        }
        0x03 => {
            valid_stream(stream)?;
            if len == 0 {
                return Err(WireError("DATA frame must carry at least 1 byte.".into()));
            }
            Ok(Frame::Data {
                stream_id: stream,
                data: p.to_vec(),
            })
        }
        0x04 => {
            valid_stream(stream)?;
            if len != 4 {
                return Err(WireError(format!(
                    "Invalid WINDOW_UPDATE payload length: {len}."
                )));
            }
            let delta = u32::from_be_bytes(p.try_into().expect("len checked to be 4"));
            valid_window(delta)?;
            Ok(Frame::WindowUpdate {
                stream_id: stream,
                delta,
            })
        }
        0x05 => {
            valid_stream(stream)?;
            if len != 0 {
                return Err(WireError(format!("Invalid FIN payload length: {len}.")));
            }
            Ok(Frame::Fin { stream_id: stream })
        }
        0x06 => {
            valid_stream(stream)?;
            if !(2..=2 + MAX_REASON_BYTES).contains(&len) {
                return Err(WireError(format!("Invalid RESET payload length: {len}.")));
            }
            Ok(Frame::Reset {
                stream_id: stream,
                code: ResetCode::decode(u16::from_be_bytes(
                    p[..2].try_into().expect("len checked to be at least 2"),
                )),
                reason: utf8_reason(&p[2..])?,
            })
        }
        0x07 | 0x08 => {
            if stream != 0 {
                return Err(WireError("PING/PONG must use streamID 0.".into()));
            }
            if len != 8 {
                return Err(WireError(format!(
                    "Invalid PING/PONG payload length: {len}."
                )));
            }
            let token: [u8; 8] = p.try_into().expect("len checked to be 8");
            if kind == 0x07 {
                Ok(Frame::Ping { token })
            } else {
                Ok(Frame::Pong { token })
            }
        }
        0x09 => {
            if stream != 0 {
                return Err(WireError("GOAWAY must use streamID 0.".into()));
            }
            if !(2..=2 + MAX_REASON_BYTES).contains(&len) {
                return Err(WireError(format!("Invalid GOAWAY payload length: {len}.")));
            }
            Ok(Frame::GoAway {
                code: ResetCode::decode(u16::from_be_bytes(
                    p[..2].try_into().expect("len checked to be at least 2"),
                )),
                reason: utf8_reason(&p[2..])?,
            })
        }
        other => Err(WireError(format!("Unknown stream frame type: {other}."))),
    }
}

fn valid_stream(id: u32) -> Result<(), WireError> {
    if id == 0 {
        Err(WireError("Stream ID must be non-zero.".into()))
    } else {
        Ok(())
    }
}
fn valid_port(port: u16) -> Result<(), WireError> {
    if port == 0 {
        Err(WireError(format!("Invalid port: {port}.")))
    } else {
        Ok(())
    }
}
fn valid_window(window: u32) -> Result<(), WireError> {
    if window == 0 || window > MAX_STREAM_WINDOW_BYTES {
        Err(WireError(format!("Invalid window/credit size: {window}.")))
    } else {
        Ok(())
    }
}
fn valid_host(host: &str) -> bool {
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'%' | b'-'))
}
fn utf8_reason(bytes: &[u8]) -> Result<String, WireError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| WireError("Frame contains invalid UTF-8.".into()))
}
fn truncate_utf8(value: &str, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for ch in value.chars() {
        let mut buf = [0; 4];
        let encoded = ch.encode_utf8(&mut buf).as_bytes();
        if out.len() + encoded.len() > max {
            break;
        }
        out.extend_from_slice(encoded);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_round_trips() {
        let frames = [
            Frame::Open {
                stream_id: 7,
                host: "example.test".into(),
                port: 443,
                initial_window: 8192,
            },
            Frame::Opened {
                stream_id: 7,
                initial_window: 4096,
            },
            Frame::Data {
                stream_id: 7,
                data: vec![1, 2, 3],
            },
            Frame::WindowUpdate {
                stream_id: 7,
                delta: 8192,
            },
            Frame::Fin { stream_id: 7 },
            Frame::Reset {
                stream_id: 7,
                code: ResetCode::PolicyDenied,
                reason: "blocked".into(),
            },
            Frame::Ping {
                token: *b"12345678",
            },
            Frame::Pong {
                token: *b"abcdefgh",
            },
            Frame::GoAway {
                code: ResetCode::AttachmentClosed,
                reason: "done".into(),
            },
        ];
        for frame in frames {
            assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
        }
    }

    #[test]
    fn malformed_headers_and_open_fields_are_rejected() {
        assert!(decode(&[0; 9]).is_err());
        let mut frame = encode(&Frame::Fin { stream_id: 1 }).unwrap();
        frame[0] = 2;
        assert!(
            decode(&frame)
                .unwrap_err()
                .0
                .contains("Unsupported stream protocol")
        );
        assert!(
            encode(&Frame::Open {
                stream_id: 1,
                host: "localhost/secret".into(),
                port: 80,
                initial_window: 4_096
            })
            .is_err()
        );
        assert!(
            encode(&Frame::Data {
                stream_id: 0,
                data: vec![1]
            })
            .is_err()
        );
    }

    #[test]
    fn rejects_payload_lengths_and_accepts_max_data_frame() {
        let max = Frame::Data {
            stream_id: 1,
            data: vec![7; MAX_FRAME_PAYLOAD_BYTES],
        };
        assert_eq!(decode(&encode(&max).unwrap()).unwrap(), max);
        let mut bad = encode(&Frame::Fin { stream_id: 1 }).unwrap();
        bad[9] = 1;
        assert!(
            decode(&bad)
                .unwrap_err()
                .0
                .contains("Frame length mismatch")
        );
    }
}
