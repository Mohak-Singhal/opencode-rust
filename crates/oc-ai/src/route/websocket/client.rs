//! The WebSocket client of upstream's runtime: Bun 1.4.4's global `WebSocket`, constructed the way
//! `core/src/effect/websocket-constructor.ts` does it (handshake headers, optional `proxy`).
//!
//! - Connection: direct, or through an HTTP `CONNECT` tunnel ([`super::proxy`]): `CONNECT host:port HTTP/1.1`,
//!   `Host: host:port`, `Proxy-Connection: Keep-Alive` and `Proxy-Authorization` from the proxy URL's credentials;
//!   any 2xx answer opens the tunnel. An `https:` proxy gets TLS first (to the proxy's name, with the same trust);
//!   a `wss:` target then gets its own TLS inside the tunnel.
//! - Upgrade request (`build_request_body`): `GET <path> HTTP/1.1`, `Host` (port only when not the default),
//!   `Connection: Upgrade`, `Upgrade: websocket`, `Sec-WebSocket-Version: 13`,
//!   `Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits`, `Sec-WebSocket-Key`, then the caller's
//!   headers.
//! - Upgrade response (`validate_upgrade`): `101`, `Connection` listing `upgrade`, `Upgrade: websocket`, the
//!   expected `Sec-WebSocket-Accept`, `Sec-WebSocket-Version` 13 when present, no `Sec-WebSocket-Protocol`, and at
//!   most one `Sec-WebSocket-Extensions`, which must be a valid `permessage-deflate` answer (RFC 7692).
//! - permessage-deflate (`WebSocketDeflate.rs`): inbound messages with RSV1 are inflated (raw DEFLATE, the
//!   `00 00 ff ff` tail restored, the window reset after a final block or with `server_no_context_takeover`);
//!   outbound text of 860 bytes or more is compressed (level 6, the negotiated `client_max_window_bits`, at least 9,
//!   sync flush with the tail removed, reset with `client_no_context_takeover`).
//! - Frames: client frames are masked; a ping is answered with a pong; messages are limited to 128 MiB (after
//!   inflation). Protocol errors fail the socket like Bun's (`WebSocket connection to '<url>' failed: <reason>`).

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use base64::Engine;
use sha1::Digest;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use super::proxy::{self, ProxyConfig};
use crate::route::Headers;

mod connect;
mod deflate;
mod frames;
mod handshake;

pub(crate) use connect::{Failure, connect};
pub use deflate::{Compressor, Decompressor, InflateError};
pub(crate) use frames::Writer;
pub use frames::{
    Inbound, OP_BINARY, OP_CLOSE, OP_CONTINUATION, OP_PING, OP_PONG, OP_TEXT, ProtocolError,
    Reader, encode_frame,
};
pub(crate) use handshake::Head;
use handshake::*;
pub use handshake::{accept_key, connect_request, fetch_headers, upgrade_request};

/// The extension offer of Bun's `WebSocket` (`WebSocketOptions::extensions`).
pub const EXTENSIONS_OFFER: &str = "permessage-deflate; client_max_window_bits";
/// Bun's `MIN_COMPRESS_SIZE`: shorter messages are sent uncompressed.
pub const MIN_COMPRESS_SIZE: usize = 860;
/// Bun's `WebSocketConnectedOptions.max_payload_length` for the global `WebSocket`.
pub const MAX_PAYLOAD: usize = 128 * 1024 * 1024;
/// Largest response head accepted (Bun: `--max-http-header-size` 16 KiB + 1 KiB).
const MAX_HEAD: usize = 16 * 1024 + 1024;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub(crate) type BoxIo = Box<dyn Io>;

/// A failed connection attempt: the text after `WebSocket connection to '<url>' failed: `, or a constructor
/// exception (thrown before any connection).
#[derive(Debug)]
pub(crate) enum ConnectFailure {
    /// `new WebSocket(...)` threw (a rejected proxy URL).
    Thrown(String),
    /// The error event of a socket that never opened.
    Failed(Failure),
}

/// Negotiated permessage-deflate parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeflateParams {
    pub server_max_window_bits: u8,
    pub client_max_window_bits: u8,
    pub server_no_context_takeover: bool,
    pub client_no_context_takeover: bool,
}

impl Default for DeflateParams {
    fn default() -> Self {
        Self {
            server_max_window_bits: 15,
            client_max_window_bits: 15,
            server_no_context_takeover: false,
            client_no_context_takeover: false,
        }
    }
}

/// An upgraded connection.
pub(crate) struct Upgraded {
    pub io: BoxIo,
    /// Bytes read after the upgrade response (the first frames).
    pub leftover: Vec<u8>,
    pub deflate: Option<DeflateParams>,
}

/// `parseDeflateResponse`: the negotiated parameters of an answer to [`EXTENSIONS_OFFER`], `None` for another
/// extension, an unknown or repeated parameter, or a missing or out-of-range window size.
pub fn parse_deflate_response(response: &str) -> Option<DeflateParams> {
    let mut parts = response.split(';').map(|p| p.trim_matches([' ', '\t']));
    if parts.next()? != "permessage-deflate" {
        return None;
    }
    let mut params = DeflateParams::default();
    let (mut server_bits, mut client_bits) = (None, None);
    for part in parts {
        let (key, bits) = match part.split_once('=') {
            Some((key, value)) => (key, Some(parse_window_bits(value)?)),
            None => (part, None),
        };
        match (key, bits) {
            ("server_no_context_takeover", None) if !params.server_no_context_takeover => {
                params.server_no_context_takeover = true
            }
            ("client_no_context_takeover", None) if !params.client_no_context_takeover => {
                params.client_no_context_takeover = true
            }
            ("server_max_window_bits", Some(_)) if server_bits.is_none() => server_bits = bits,
            ("client_max_window_bits", Some(_)) if client_bits.is_none() => client_bits = bits,
            _ => return None,
        }
    }
    params.server_max_window_bits = server_bits.unwrap_or(params.server_max_window_bits);
    params.client_max_window_bits = client_bits.unwrap_or(params.client_max_window_bits);
    Some(params)
}

fn parse_window_bits(value: &str) -> Option<u8> {
    let digits = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
        .as_bytes();
    let bits = match *digits {
        [d @ b'0'..=b'9'] => d - b'0',
        [b'1', d @ b'0'..=b'9'] => 10 + (d - b'0'),
        _ => return None,
    };
    (8..=15).contains(&bits).then_some(bits)
}

#[cfg(test)]
mod tests;
