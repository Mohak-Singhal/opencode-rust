//! A local stand-in for the OpenTunnel service, for tests: the HTTP API, a certificate authority that signs the
//! tunnel's certificate request, the bridge WebSocket, and a public TLS listener that routes by SNI like the relay.
//! Every request and bridge message is recorded, so a client's traffic can be compared with the SDK's.
//!
//! Nothing here talks to the real service: it only listens on 127.0.0.1.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use url::Url;

mod api;
mod bridge;
mod csr;
mod issuing;
mod public;

use self::api::{admin, admin_log, bind, certificate, connect, create, get_tunnel, remove};
use self::bridge::bridge;
pub use self::csr::{CsrInfo, parse_csr};
use self::issuing::{hex_decode, hex_encode, issue, public_state};
pub use self::public::client_hello_sni;
use self::public::public_connection;

/// Behaviour switches, changeable while running.
#[derive(Debug, Clone)]
pub struct Options {
    /// `GET certificate` answers `issuing` this many times before `ready`.
    pub issuing_polls: u32,
    /// Issuance ends in `{type: "failed", reason}`.
    pub fail_issuance: Option<String>,
    /// `POST /api/tunnel` fails with this status and `_tag`.
    pub create_error: Option<(u16, String)>,
    /// `GET /api/tunnel/:id/certificate` fails with this status and `_tag`.
    pub certificate_error: Option<(u16, String)>,
    pub heartbeat_ms: u64,
    pub idle_timeout_ms: u64,
    /// Attach is refused with this code.
    pub attach_error: Option<String>,
    /// The bridge upgrade answers without a subprotocol.
    pub omit_subprotocol: bool,
    /// The bridge upgrade is refused with this HTTP status.
    pub refuse_upgrade: Option<u16>,
    /// Days the issued certificates are valid.
    pub validity_days: i64,
    /// Hostnames are `<random>.<suffix>`.
    pub hostname_suffix: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            issuing_polls: 1,
            fail_issuance: None,
            create_error: None,
            certificate_error: None,
            heartbeat_ms: 15_000,
            idle_timeout_ms: 45_000,
            attach_error: None,
            omit_subprotocol: false,
            refuse_upgrade: None,
            validity_days: 90,
            hostname_suffix: "fake-opentunnel.test".into(),
        }
    }
}

#[derive(Debug, Clone)]
struct TunnelRecord {
    id: String,
    hostname: String,
    token: String,
    certificate_id: Option<String>,
    /// `issuing` answers left before the certificate is ready.
    polls: u32,
    state: Value,
}

enum ToBridge {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
    Drop,
}

struct Bridge {
    #[allow(dead_code)]
    tunnel: String,
    hostname: String,
    tx: mpsc::UnboundedSender<ToBridge>,
    conns: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<ToPublic>>>>,
}

enum ToPublic {
    Data(Vec<u8>),
    End,
    Reset,
}

struct Ca {
    cert: rcgen::Certificate,
    key: rcgen::KeyPair,
}

struct Inner {
    options: Mutex<Options>,
    tunnels: Mutex<HashMap<String, TunnelRecord>>,
    bridges: Mutex<Vec<Arc<Bridge>>>,
    log: Mutex<Vec<Value>>,
    ca: Ca,
    ca_pem: String,
    next: AtomicU32,
    next_conn: AtomicU32,
}

impl Inner {
    fn record(&self, entry: Value) {
        self.log.lock().push(entry);
    }

    fn id(&self, prefix: &str) -> String {
        format!("{prefix}_{:04}", self.next.fetch_add(1, Ordering::SeqCst))
    }
}

/// A running fake service.
#[derive(Clone)]
pub struct FakeRelay {
    /// The API base URL to give a client.
    pub api: Url,
    /// Where public TLS connections are accepted (routed by SNI).
    pub public: SocketAddr,
    inner: Arc<Inner>,
}

fn random_label(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..len)
        .map(|_| ALPHABET[rand::random_range(0..ALPHABET.len())] as char)
        .collect()
}

fn error_response(status: u16, tag: &str, message: &str, extra: Value) -> Response {
    let mut body = json!({ "_tag": tag, "message": message });
    if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            b.insert(k.clone(), v.clone());
        }
    }
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
        axum::Json(body),
    )
        .into_response()
}

fn headers_json(headers: &HeaderMap) -> Value {
    let mut out = serde_json::Map::new();
    for (name, value) in headers {
        out.insert(
            name.as_str().to_string(),
            Value::String(value.to_str().unwrap_or("").to_string()),
        );
    }
    Value::Object(out)
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(String::from)
}

// ---- DER helpers for reading the certificate request ----------------------------------------------------------

impl FakeRelay {
    /// Starts the fake on 127.0.0.1 (two ephemeral ports).
    pub async fn start(options: Options) -> FakeRelay {
        let key = rcgen::KeyPair::generate().expect("ca key");
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("ca params");
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Fake OpenTunnel Test CA");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key).expect("ca cert");
        let ca_pem = cert.pem();
        let inner = Arc::new(Inner {
            options: Mutex::new(options),
            tunnels: Mutex::new(HashMap::new()),
            bridges: Mutex::new(Vec::new()),
            log: Mutex::new(Vec::new()),
            ca: Ca { cert, key },
            ca_pem,
            next: AtomicU32::new(1),
            next_conn: AtomicU32::new(1),
        });
        let app = Router::new()
            .route("/api/tunnel", post(create))
            .route("/api/tunnel/{id}", get(get_tunnel).delete(remove))
            .route("/api/tunnel/{id}/certificate", post(bind).get(certificate))
            .route("/api/tunnel/{id}/connect", get(connect))
            .route("/__fake/log", get(admin_log))
            .route("/__fake/{action}", post(admin))
            .with_state(inner.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let api_addr = listener.local_addr().expect("api addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let public = TcpListener::bind("127.0.0.1:0").await.expect("bind public");
        let public_addr = public.local_addr().expect("public addr");
        let public_inner = inner.clone();
        tokio::spawn(async move {
            while let Ok((socket, peer)) = public.accept().await {
                tokio::spawn(public_connection(public_inner.clone(), socket, peer));
            }
        });
        FakeRelay {
            api: Url::parse(&format!("http://{api_addr}")).expect("url"),
            public: public_addr,
            inner,
        }
    }

    /// The PEM of the CA that signs tunnel certificates (trust it to reach a tunnel's public address).
    pub fn ca_pem(&self) -> &str {
        &self.inner.ca_pem
    }

    /// Requests and bridge messages so far.
    pub fn log(&self) -> Vec<Value> {
        self.inner.log.lock().clone()
    }

    pub fn clear_log(&self) {
        self.inner.log.lock().clear();
    }

    pub fn options(&self, f: impl FnOnce(&mut Options)) {
        f(&mut self.inner.options.lock())
    }

    /// `(id, hostname, token)` of every tunnel created.
    pub fn tunnels(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<_> = self
            .inner
            .tunnels
            .lock()
            .values()
            .map(|t| (t.id.clone(), t.hostname.clone(), t.token.clone()))
            .collect();
        out.sort();
        out
    }

    /// Attached bridges.
    pub fn bridges(&self) -> usize {
        self.inner.bridges.lock().len()
    }

    fn send_all(&self, make: impl Fn() -> ToBridge) {
        for bridge in self.inner.bridges.lock().iter() {
            let _ = bridge.tx.send(make());
        }
    }

    pub fn drain(&self, reason: &str) {
        let text = json!({"type": "drain", "reason": reason}).to_string();
        self.send_all(|| ToBridge::Text(text.clone()));
    }

    pub fn ping(&self, time_sent: Value) {
        let text = json!({"type": "ping", "time_sent": time_sent}).to_string();
        self.send_all(|| ToBridge::Text(text.clone()));
    }

    /// Sends raw text to every bridge.
    pub fn send_text(&self, text: &str) {
        self.send_all(|| ToBridge::Text(text.to_string()));
    }

    pub fn close_bridges(&self, code: u16, reason: &str) {
        self.send_all(|| ToBridge::Close(code, reason.to_string()));
    }

    /// Drops every bridge's TCP connection without a close frame.
    pub fn drop_bridges(&self) {
        self.send_all(|| ToBridge::Drop);
    }

    /// Issues every tunnel a new certificate (a server-side renewal).
    pub fn renew(&self) {
        let mut tunnels = self.inner.tunnels.lock();
        for tunnel in tunnels.values_mut() {
            if let Some(point) = tunnel
                .state
                .get("_point")
                .and_then(Value::as_str)
                .map(String::from)
            {
                let point = hex_decode(&point);
                tunnel.state = issue(&self.inner, &tunnel.hostname, &point);
            }
        }
    }
}
