//! A running tunnel (`client/src/effect/tunnel.ts`): one bridge session at a time, reconnecting with backoff until
//! closed or a fatal error (an attach error that will not change on retry, or a proxy the bridge cannot use). Each
//! public connection the relay opens is a TLS session that terminates here, with the tunnel's own certificate, and is
//! forwarded to the route's `host:port` target, after a PROXY protocol header when the route asks for one.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::{Notify, oneshot, watch};

use crate::api::Api;
use crate::bridge::{code, timing};
use crate::routes::{Resolved, resolve_routes};
pub use crate::routes::{Route, Routes};
use crate::storage::{Identity, parse_date};

mod session;

use session::session;

/// Bytes queued on the WebSocket before local sockets stop being read.
const HIGH_WATER_MARK: usize = 1024 * 1024;
const LOW_WATER_MARK: usize = 256 * 1024;
/// Bytes buffered for one public connection before it is treated as stalled.
const STALLED_CHANNEL_BYTES: usize = 8 * 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// How often to check for a renewed certificate: rarely while the current one is fresh, every minute once renewal
/// is due (it completes within minutes).
const CERTIFICATE_CHECK_FRESH: Duration = Duration::from_secs(12 * 60 * 60);
const CERTIFICATE_CHECK_DUE: Duration = Duration::from_secs(60);
const RENEWAL_WINDOW_MS: i64 = 30 * DAY_MS;

/// Tunnel events, as the SDK's `ClientEvent`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Event {
    Connecting {
        attempt: u32,
    },
    Connected {
        session: String,
        routes: Vec<String>,
    },
    Disconnected {
        reason: String,
    },
    Reconnecting {
        attempt: u32,
        #[serde(rename = "delayMs")]
        delay_ms: u64,
    },
    /// Another bridge holds a route (`attach_error` `route_conflict`). `routes` are the ones this attach claimed:
    /// the server does not say which is held.
    RouteConflict {
        routes: Vec<String>,
    },
    ConnectionOpened {
        conn: u32,
        route: String,
        peer: String,
    },
    ConnectionClosed {
        conn: u32,
        route: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CertificateRenewed {
        expiry: String,
    },
    Stopped {
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// `Bridge attach failed: <code>` (`OpenTunnelAttachError`), which stops the tunnel for good.
#[derive(Debug, Clone, PartialEq)]
pub struct AttachError {
    pub code: String,
}

impl std::fmt::Display for AttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code == code::ROUTE_CONFLICT {
            write!(
                f,
                "Bridge attach failed: {} (another client holds a route)",
                self.code
            )
        } else {
            write!(f, "Bridge attach failed: {}", self.code)
        }
    }
}

/// Why a tunnel stopped for good.
#[derive(Debug, Clone, PartialEq)]
pub enum Fatal {
    /// `OpenTunnelAttachError`
    Attach(AttachError),
    /// A plain `Error`: the environment selects a proxy the bridge cannot use.
    Error(String),
}

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fatal::Attach(e) => write!(f, "{e}"),
            Fatal::Error(message) => f.write_str(message),
        }
    }
}

/// Codes that stop the tunnel instead of reconnecting.
fn fatal_attach_code(value: &str) -> bool {
    value == code::BAD_TOKEN || value == code::CERT_NOT_READY
}

/// What to do when another bridge holds a route (`onRouteConflict`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnRouteConflict {
    /// Retry with backoff, taking the route over once the other bridge goes away.
    #[default]
    Retry,
    /// Stop the tunnel with the `route_conflict` attach error.
    Fail,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Status {
    pub state: String,
    pub hostname: String,
    pub routes: Routes,
    pub connections: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(rename = "lastError", skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(rename = "connectedAt", skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<i64>,
}

/// The TLS server configuration for an identity (`Tls.createSecureContext({key, cert: certificate + "\n" + chain})`).
pub fn server_config(identity: &Identity) -> Result<Arc<rustls::ServerConfig>, String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let bundle = format!("{}\n{}", identity.certificate, identity.chain);
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(bundle.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|e| format!("Invalid tunnel certificate: {e:?}"))?;
    if certs.is_empty() {
        return Err("Invalid tunnel certificate: no certificate".into());
    }
    let key = PrivateKeyDer::from_pem_slice(identity.private_key.as_bytes())
        .map_err(|e| format!("Invalid tunnel private key: {e:?}"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("Invalid tunnel certificate: {e}"))?;
    Ok(Arc::new(config))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn backoff(attempt: u32) -> u64 {
    let base = (timing::RECONNECT_BACKOFF_MIN_MS as f64 * 2f64.powi(attempt.min(16) as i32))
        .min(timing::RECONNECT_BACKOFF_MAX_MS as f64);
    (base / 2.0 + rand::random::<f64>() * (base / 2.0)).round() as u64
}

fn same_names(left: &Routes, right: &Routes) -> bool {
    left.keys().eq(right.keys())
}

type EventSink = Arc<dyn Fn(Event) + Send + Sync>;
type RenewSink = Arc<dyn Fn(Identity) + Send + Sync>;

pub struct Options {
    /// The API, whose transport also carries the bridge's proxy.
    pub api: Api,
    pub identity: Identity,
    pub routes: Routes,
    pub on_route_conflict: OnRouteConflict,
    pub on_event: EventSink,
    pub on_renewed: RenewSink,
}

#[derive(Debug, Clone, PartialEq)]
enum End {
    Shutdown,
    RoutesChanged,
    Fatal(Fatal),
    Retry { error: String, attached: bool },
}

struct Shared {
    api: Api,
    on_route_conflict: OnRouteConflict,
    on_event: EventSink,
    on_renewed: RenewSink,
    identity: Mutex<Identity>,
    tls: Mutex<Arc<rustls::ServerConfig>>,
    routes: Mutex<Routes>,
    resolved: Mutex<BTreeMap<String, Resolved>>,
    status: Mutex<Status>,
    shutdown: watch::Sender<bool>,
    /// Ends the current session early (routes changed or shutdown).
    interrupt: Mutex<Option<oneshot::Sender<End>>>,
    wake: Notify,
}

impl Shared {
    fn emit(&self, event: Event) {
        (self.on_event)(event)
    }

    fn is_shutdown(&self) -> bool {
        *self.shutdown.borrow()
    }
}

/// How the tunnel ended.
pub type Closed = Result<(), Fatal>;

/// A running tunnel.
pub struct Tunnel {
    shared: Arc<Shared>,
    ready: Option<oneshot::Receiver<Closed>>,
    closed: watch::Receiver<Option<Closed>>,
}

impl Tunnel {
    /// Starts the tunnel. Fails only when the identity's certificate or key cannot be loaded.
    pub fn start(options: Options) -> Result<Tunnel, String> {
        let resolved = resolve_routes(&options.routes)?;
        let tls = server_config(&options.identity)?;
        let (shutdown, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            api: options.api,
            on_route_conflict: options.on_route_conflict,
            on_event: options.on_event,
            on_renewed: options.on_renewed,
            status: Mutex::new(Status {
                state: "connecting".into(),
                hostname: options.identity.hostname.clone(),
                routes: options.routes.clone(),
                ..Default::default()
            }),
            identity: Mutex::new(options.identity),
            tls: Mutex::new(tls),
            routes: Mutex::new(options.routes),
            resolved: Mutex::new(resolved),
            shutdown,
            interrupt: Mutex::new(None),
            wake: Notify::new(),
        });
        let (ready_tx, ready_rx) = oneshot::channel();
        let (closed_tx, closed_rx) = watch::channel(None);
        let run_shared = shared.clone();
        tokio::spawn(async move {
            let ready = Arc::new(Mutex::new(Some(ready_tx)));
            let result = run(run_shared, ready.clone()).await;
            if let Some(tx) = ready.lock().take() {
                let _ = tx.send(result.clone());
            }
            let _ = closed_tx.send(Some(result));
        });
        tokio::spawn(refresh_certificate(shared.clone()));
        Ok(Tunnel {
            shared,
            ready: Some(ready_rx),
            closed: closed_rx,
        })
    }

    /// Resolves once the bridge first attaches (or the tunnel is closed first); fails on a fatal attach error.
    pub async fn ready(&mut self) -> Closed {
        match self.ready.take() {
            Some(rx) => rx.await.unwrap_or(Ok(())),
            None => Ok(()),
        }
    }

    /// Resolves when the tunnel stops: `Ok` after [`Tunnel::close`], the attach error otherwise.
    pub fn closed(&self) -> impl std::future::Future<Output = Closed> + Send + 'static {
        let mut rx = self.closed.clone();
        async move {
            loop {
                if let Some(result) = rx.borrow().clone() {
                    return result;
                }
                if rx.changed().await.is_err() {
                    return Ok(());
                }
            }
        }
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().clone()
    }

    pub fn identity(&self) -> Identity {
        self.shared.identity.lock().clone()
    }

    /// `getUrls`: the public URL of each current route.
    pub fn urls(&self) -> BTreeMap<String, String> {
        let hostname = self.shared.identity.lock().hostname.clone();
        crate::routes::public_urls(&self.shared.routes.lock(), &hostname)
    }

    /// Replaces the routes. Changing only targets applies to new connections immediately; adding or removing names
    /// re-attaches the bridge.
    pub fn set_routes(&self, routes: Routes) -> Result<(), String> {
        let resolved = resolve_routes(&routes)?;
        let changed = {
            let mut current = self.shared.routes.lock();
            let changed = !same_names(&current, &routes);
            *self.shared.resolved.lock() = resolved;
            *current = routes.clone();
            changed
        };
        self.shared.status.lock().routes = routes;
        if changed && let Some(tx) = self.shared.interrupt.lock().take() {
            let _ = tx.send(End::RoutesChanged);
        }
        self.shared.wake.notify_waiters();
        Ok(())
    }

    /// Stops the tunnel and waits for it to finish.
    pub async fn close(&self) {
        let _ = self.shared.shutdown.send(true);
        if let Some(tx) = self.shared.interrupt.lock().take() {
            let _ = tx.send(End::Shutdown);
        }
        self.shared.wake.notify_waiters();
        let _ = self.closed().await;
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.shared.shutdown.send(true);
        if let Some(tx) = self.shared.interrupt.lock().take() {
            let _ = tx.send(End::Shutdown);
        }
        self.shared.wake.notify_waiters();
    }
}

async fn sleep_or_wake(shared: &Shared, delay: Duration) {
    let mut shutdown = shared.shutdown.subscribe();
    tokio::select! {
        _ = tokio::time::sleep(delay) => {}
        _ = shared.wake.notified() => {}
        _ = shutdown.wait_for(|v| *v) => {}
    }
}

async fn run(shared: Arc<Shared>, ready: Arc<Mutex<Option<oneshot::Sender<Closed>>>>) -> Closed {
    let mut attempt: u32 = 0;
    while !shared.is_shutdown() {
        if shared.routes.lock().is_empty() {
            shared.status.lock().state = "waiting-routes".into();
            sleep_or_wake(&shared, Duration::from_secs(u32::MAX as u64 / 2)).await;
            continue;
        }
        shared.status.lock().state = "connecting".into();
        shared.emit(Event::Connecting { attempt });
        let end = session(&shared, &ready).await;
        {
            let mut status = shared.status.lock();
            status.session = None;
            status.connections = 0;
        }
        match end {
            End::Shutdown => break,
            End::Fatal(error) => {
                {
                    let mut status = shared.status.lock();
                    status.state = "stopped".into();
                    status.last_error = Some(error.to_string());
                }
                shared.emit(Event::Stopped {
                    error: Some(error.to_string()),
                });
                return Err(error);
            }
            End::RoutesChanged => {
                shared.emit(Event::Disconnected {
                    reason: "routes changed".into(),
                });
                attempt = 0;
                continue;
            }
            End::Retry { error, attached } => {
                if attached {
                    attempt = 0;
                }
                shared.emit(Event::Disconnected {
                    reason: error.clone(),
                });
                let delay = backoff(attempt);
                attempt += 1;
                {
                    let mut status = shared.status.lock();
                    status.state = "reconnecting".into();
                    status.last_error = Some(error);
                }
                shared.emit(Event::Reconnecting {
                    attempt,
                    delay_ms: delay,
                });
                sleep_or_wake(&shared, Duration::from_millis(delay)).await;
            }
        }
    }
    shared.status.lock().state = "stopped".into();
    shared.emit(Event::Stopped { error: None });
    Ok(())
}

/// Fetches the server's current certificate and, when the server has renewed it, uses it for new connections.
/// Checks on start, then on a timer.
async fn refresh_certificate(shared: Arc<Shared>) {
    loop {
        if shared.is_shutdown() {
            return;
        }
        let (id, token, current) = {
            let identity = shared.identity.lock();
            (
                identity.id.clone(),
                identity.token.clone(),
                identity.certificate.clone(),
            )
        };
        // Closing the tunnel aborts a check in flight.
        let mut shutdown = shared.shutdown.subscribe();
        let checked = tokio::select! {
            state = shared.api.current_certificate(&token, &id) => state,
            _ = shutdown.wait_for(|v| *v) => return,
        };
        if let Some(state) = checked {
            let text = |key: &str| {
                state
                    .get(key)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            };
            if state.get("type").and_then(|v| v.as_str()) == Some("ready")
                && let (Some(certificate), Some(expiry)) = (text("certificate"), text("expiry"))
                && certificate != current
                && let Some(expiry_date) = parse_date(expiry)
            {
                let renewed = Identity {
                    certificate: certificate.to_string(),
                    chain: state
                        .get("chain")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    certificate_expiry: expiry_date,
                    ..shared.identity.lock().clone()
                };
                // A certificate that does not load keeps the current one serving.
                if let Ok(config) = server_config(&renewed) {
                    *shared.tls.lock() = config;
                    *shared.identity.lock() = renewed.clone();
                    (shared.on_renewed)(renewed);
                    shared.emit(Event::CertificateRenewed {
                        expiry: expiry.to_string(),
                    });
                }
            }
        }
        if shared.is_shutdown() {
            return;
        }
        let expiry = shared.identity.lock().certificate_expiry.timestamp_millis();
        let due = expiry - now_ms() < RENEWAL_WINDOW_MS;
        let delay = if due {
            CERTIFICATE_CHECK_DUE
        } else {
            CERTIFICATE_CHECK_FRESH
        };
        let mut shutdown = shared.shutdown.subscribe();
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = shutdown.wait_for(|v| *v) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_stays_in_range() {
        for attempt in 0..40 {
            let base = (250f64 * 2f64.powi(attempt.min(16) as i32)).min(30_000.0);
            let delay = backoff(attempt) as f64;
            assert!(
                delay >= (base / 2.0).floor() && delay <= base,
                "{attempt}: {delay}"
            );
        }
    }

    #[test]
    fn events_serialize_like_the_sdk() {
        let json = |e: Event| serde_json::to_string(&e).unwrap();
        assert_eq!(
            json(Event::Reconnecting {
                attempt: 1,
                delay_ms: 200
            }),
            r#"{"type":"reconnecting","attempt":1,"delayMs":200}"#
        );
        assert_eq!(
            json(Event::Stopped { error: None }),
            r#"{"type":"stopped"}"#
        );
        assert_eq!(
            json(Event::ConnectionClosed {
                conn: 1,
                route: "r".into(),
                error: None
            }),
            r#"{"type":"connection-closed","conn":1,"route":"r"}"#
        );
    }
}
