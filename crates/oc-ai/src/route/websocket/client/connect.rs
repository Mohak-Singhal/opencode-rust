//! Opening the socket: TCP, the optional proxy tunnel, TLS, the upgrade exchange and its validation.

use super::handshake::{Head, accept_key, connect_request, read_head, upgrade_request};
use super::{BoxIo, ConnectFailure, DeflateParams, Upgraded, parse_deflate_response};
use crate::route::Headers;
use crate::route::websocket::proxy;
use crate::route::websocket::proxy::ProxyConfig;
use base64::Engine;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};

/// A stream that yields `prefix` before reading from `inner` (bytes read past a `CONNECT` answer).
struct Prefixed {
    prefix: Vec<u8>,
    inner: BoxIo,
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let n = self.prefix.len().min(buf.remaining());
            buf.put_slice(&self.prefix[..n]);
            self.prefix.drain(..n);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

async fn tls(io: BoxIo, host: &str) -> Result<BoxIo, String> {
    let name = rustls::pki_types::ServerName::try_from(strip_brackets(host).to_string())
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    let connector = tokio_rustls::TlsConnector::from(oc_util::http::websocket_tls());
    let stream = connector
        .connect(name, io)
        .await
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    Ok(Box::new(stream))
}

/// Why a socket never opened: the error event's message, and the system code Bun puts on the event's error
/// (`ECONNREFUSED`, `ENOTFOUND`, ...).
#[derive(Debug)]
pub(crate) struct Failure {
    pub text: String,
    pub code: Option<&'static str>,
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Failure { text, code: None }
    }
}

async fn tcp(host: &str, port: u16) -> Result<BoxIo, Failure> {
    let stream = tokio::net::TcpStream::connect((strip_brackets(host), port))
        .await
        .map_err(|e| {
            let code = match e.kind() {
                io::ErrorKind::TimedOut => Some("ETIMEDOUT"),
                _ => crate::route::transport::system_code(&e),
            };
            Failure {
                text: "Failed to connect".into(),
                code,
            }
        })?;
    let _ = stream.set_nodelay(true);
    Ok(Box::new(stream))
}

/// Opens the tunnel through `proxy` to `host:port`.
async fn tunnel(proxy: &ProxyConfig, host: &str, port: u16) -> Result<BoxIo, Failure> {
    let mut io = tcp(&proxy.host, proxy.port).await?;
    if proxy.https {
        io = tls(io, &proxy.host).await?;
    }
    io.write_all(&connect_request(host, port, proxy.authorization.as_deref()))
        .await
        .map_err(|_| "Failed to write".to_string())?;
    io.flush()
        .await
        .map_err(|_| "Failed to write".to_string())?;
    let mut buf = Vec::new();
    let head = read_head(&mut io, &mut buf).await?;
    if !(200..300).contains(&head.status) {
        let reason = if head.status == 407 {
            "Proxy authentication required"
        } else {
            "Proxy connection failed"
        };
        let status = if head.reason.is_empty() {
            head.status.to_string()
        } else {
            format!("{} {}", head.status, head.reason)
        };
        return Err(format!("{reason}: {status}").into());
    }
    Ok(if buf.is_empty() {
        io
    } else {
        Box::new(Prefixed {
            prefix: buf,
            inner: io,
        })
    })
}

/// Opens and upgrades a socket to `url` (a `ws:` / `wss:` URL), using the proxy the environment selects.
pub(crate) async fn connect(
    url: &url::Url,
    headers: &Headers,
    env: proxy::Env<'_>,
) -> Result<Upgraded, ConnectFailure> {
    let proxy = proxy::resolve(url, env).map_err(ConnectFailure::Thrown)?;
    let secure = url.scheme() == "wss";
    let host = url.host_str().unwrap_or_default().to_string();
    let port = url
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });
    let mut io = match &proxy {
        Some(proxy) => tunnel(proxy, &host, port).await,
        None => tcp(&host, port).await,
    }
    .map_err(ConnectFailure::Failed)?;
    if secure {
        io = tls(io, &host)
            .await
            .map_err(|text| ConnectFailure::Failed(text.into()))?;
    }
    let key = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    let authorization = proxy::basic_authorization(url);
    let request = upgrade_request(
        &path,
        &host,
        port,
        secure,
        &key,
        headers,
        authorization.as_deref(),
    );
    let write = async {
        io.write_all(&request).await?;
        io.flush().await
    };
    write
        .await
        .map_err(|_| ConnectFailure::Failed(String::from("Failed to write").into()))?;
    let mut buf = Vec::new();
    let head = read_head(&mut io, &mut buf)
        .await
        .map_err(|text| ConnectFailure::Failed(text.into()))?;
    let deflate = validate(&head, &key).map_err(|text| ConnectFailure::Failed(text.into()))?;
    Ok(Upgraded {
        io,
        leftover: buf,
        deflate,
    })
}

/// `validate_upgrade` (and the 101 check before it).
pub(super) fn validate(head: &Head, key: &str) -> Result<Option<DeflateParams>, String> {
    if head.status != 101 {
        return Err(format!("Expected 101 status code: {}", head.status));
    }
    let (mut upgrade, mut accept) = (None::<&str>, None::<&str>);
    let (mut connection_seen, mut connection_upgrade) = (false, false);
    let mut deflate = None;
    for (name, value) in &head.headers {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "connection" => {
                connection_seen = true;
                connection_upgrade |= value
                    .split(',')
                    .any(|t| t.trim_matches([' ', '\t']).eq_ignore_ascii_case("upgrade"));
            }
            "upgrade" if upgrade.is_none() => upgrade = Some(value),
            "sec-websocket-version" if value != "13" => {
                return Err("Invalid websocket version".into());
            }
            "sec-websocket-accept" if accept.is_none() => accept = Some(value),
            // No subprotocol is requested, so any answer is a mismatch.
            "sec-websocket-protocol" => return Err("Mismatch client protocol".into()),
            "sec-websocket-extensions" => {
                if deflate.is_some() {
                    return Err("Unsupported websocket extension".into());
                }
                deflate =
                    Some(parse_deflate_response(value).ok_or("Unsupported websocket extension")?);
            }
            _ => {}
        }
    }
    if upgrade.is_none_or(str::is_empty) {
        return Err("Missing upgrade header".into());
    }
    if !connection_seen {
        return Err("Missing connection header".into());
    }
    if accept.is_none_or(str::is_empty) {
        return Err("Missing websocket accept header".into());
    }
    if !connection_upgrade {
        return Err("Invalid connection header".into());
    }
    if !upgrade
        .unwrap_or_default()
        .eq_ignore_ascii_case("websocket")
    {
        return Err("Invalid upgrade header".into());
    }
    if accept != Some(accept_key(key).as_str()) {
        return Err("Mismatch websocket accept header".into());
    }
    Ok(deflate)
}
