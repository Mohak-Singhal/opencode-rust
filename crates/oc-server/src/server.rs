//! Startup: bind first, serve immediately (readiness-gated), compression + CORS layering.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, HttpBody};
use axum::http::{HeaderValue, Method, Request, Response as HttpResponse, StatusCode, Uri, header};
use axum::middleware::from_fn_with_state;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tower_http::compression::{CompressionLayer, Predicate};

use crate::app::{App, Status};
use crate::auth::Auth;
use crate::context::ServerMeta;
use crate::generated::Backend;
use crate::webui::{WebUi, WebUiSource};

/// First port tried when no port is given.
pub const DEFAULT_PORT: u16 = 4096;

/// Server configuration.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Bind host (default `127.0.0.1`).
    pub hostname: String,
    /// `Some(p)` binds exactly (`0` = ephemeral); `None` tries 4096 and counts up while busy.
    pub port: Option<u16>,
    /// Server password; `None`/empty is allowed only for literal loopback bindings.
    pub password: Option<String>,
    /// Extra allowed CORS origins (`--cors`).
    pub cors: Vec<String>,
    /// App version reported by `/api/info` (`"unknown"` if empty).
    pub version: String,
    /// Global tmp directory (`paths.tmp`).
    pub tmp_dir: String,
    /// Default location when a request names none (default: process cwd).
    pub cwd: Option<String>,
    /// Web UI served for every non-API path before auth (`None` = no web UI layer: non-API
    /// paths reach the API router). An empty [`WebUi`] answers 404 like an upstream build made
    /// with `--skip-web-ui`.
    pub web_ui: Option<WebUiSource>,
    /// Start in the `ready` state (otherwise call [`RunningServer::set_ready`]).
    pub ready: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            hostname: "127.0.0.1".into(),
            port: None,
            password: None,
            cors: Vec::new(),
            version: "unknown".into(),
            tmp_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            cwd: None,
            web_ui: None,
            ready: false,
        }
    }
}

/// A listening server.
pub struct RunningServer {
    url: String,
    addr: SocketAddr,
    app: Arc<App>,
    _code_mode_api: oc_tools::host::CodeModeApi,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl RunningServer {
    /// `http://host:port` of the bound listener.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// `remoteAccessDenied`: why managed policy turns off remote access, if it does, so the service skips the remote
    /// access tunnel (v2.4.6 #68919).
    pub async fn remote_access_denied(&self) -> Result<Option<String>, crate::error::ApiError> {
        self.app.backend.remote_access_denied().await
    }

    /// Bound socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Connection URLs reported by `/api/info`.
    pub fn urls(&self) -> Vec<String> {
        self.app.meta.urls()
    }

    /// Server identity (e.g. to append remote tunnel URLs).
    pub fn meta(&self) -> Arc<ServerMeta> {
        self.app.meta.clone()
    }

    /// Mark the application ready: routes are served.
    pub fn set_ready(&self) {
        self.app.set_status(Status::Ready);
    }

    /// Mark boot as failed: `/api/info` answers 500, other routes 503 `service_failed`.
    pub fn set_failed(&self) {
        self.app.set_status(Status::Failed);
    }

    /// Current lifecycle status.
    pub fn status(&self) -> Status {
        self.app.status()
    }

    /// Stop accepting connections and wait (≤ 2 s) for in-flight requests.
    pub async fn shutdown(mut self) {
        self.app.set_status(Status::Stopping);
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }

    /// Wait until the server task ends.
    pub async fn wait(mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// Compression policy mirroring Effect's `HttpMiddleware.compression()`: skip 1xx/204/206/304,
/// already-encoded bodies, `no-transform`, non-compressible types, SSE, and bodies < 1024 bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct CompressionPolicy;

fn compressible(ct: &str) -> bool {
    let t = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if t == "text/event-stream" {
        return false;
    }
    if t.starts_with("text/") {
        return true;
    }
    matches!(
        t.as_str(),
        "application/json"
            | "application/javascript"
            | "application/xml"
            | "image/svg+xml"
            | "application/wasm"
    ) || t.ends_with("+json")
        || t.ends_with("+xml")
}

impl Predicate for CompressionPolicy {
    fn should_compress<B>(&self, response: &HttpResponse<B>) -> bool
    where
        B: HttpBody,
    {
        let s = response.status();
        if s.as_u16() < 200
            || s == StatusCode::NO_CONTENT
            || s == StatusCode::PARTIAL_CONTENT
            || s == StatusCode::NOT_MODIFIED
        {
            return false;
        }
        let h = response.headers();
        if h.contains_key(header::CONTENT_ENCODING) {
            return false;
        }
        if let Some(cc) = h.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok())
            && cc
                .to_ascii_lowercase()
                .split([',', ' ', ';'])
                .any(|p| p == "no-transform")
        {
            return false;
        }
        match h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
            Some(ct) if compressible(ct) => {}
            _ => return false,
        }
        let len = h
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| response.body().size_hint().exact());
        !matches!(len, Some(n) if n < 1024)
    }
}

/// Response marker: `Vary` already named `accept-encoding` before compression (the web UI's
/// brotli assets set it themselves).
#[derive(Debug, Clone, Copy)]
struct VaryPreset;

fn vary_members(headers: &axum::http::HeaderMap) -> Vec<String> {
    headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect()
}

/// Inside compression: remember whether the handler set `Vary: accept-encoding` itself.
async fn mark_vary(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut res = next.run(req).await;
    if vary_members(res.headers())
        .iter()
        .any(|m| m.eq_ignore_ascii_case("accept-encoding"))
    {
        res.extensions_mut().insert(VaryPreset);
    }
    res
}

/// Outermost: Node's `compression` (behind Effect's middleware) adds `Vary: Accept-Encoding` when
/// it writes the headers, i.e. after CORS's `Origin`, to every response with a compressible type
/// that allows transforms and has a body, whatever its size. tower-http adds `accept-encoding` before CORS and
/// only when it compresses; rewrite to upstream's form (`Origin, Accept-Encoding`).
async fn vary_accept_encoding(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut res = next.run(req).await;
    // Nothing to compress: upstream adds no `Vary` to bodiless answers (e.g. the web UI's `HEAD`).
    let bodiless = res.body().size_hint().exact() == Some(0)
        || res.extensions().get::<crate::webui::Bodiless>().is_some();
    let preset = res.extensions().get::<VaryPreset>().is_some();
    let h = res.headers_mut();
    let before = vary_members(h);
    let mut members = before.clone();
    if !preset {
        members.retain(|m| !m.eq_ignore_ascii_case("accept-encoding"));
    }
    let transform = !h
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|cc| {
            cc.to_ascii_lowercase()
                .split([',', ' ', ';'])
                .any(|p| p == "no-transform")
        });
    let typed = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(compressible);
    if typed
        && transform
        && !bodiless
        && !members
            .iter()
            .any(|m| m == "*" || m.eq_ignore_ascii_case("accept-encoding"))
    {
        members.push("Accept-Encoding".to_string());
    }
    if members != before {
        h.remove(header::VARY);
        if let Ok(v) = axum::http::HeaderValue::from_str(&members.join(", ")) {
            h.insert(header::VARY, v);
        }
    }
    res
}

/// Build the full HTTP application (CORS → compression → cross-site check → web UI → gate → panic catch → API
/// router).
pub(crate) fn build_router(app: Arc<App>) -> Router {
    crate::router::api_router(app.clone())
        .layer(axum::middleware::from_fn(crate::error::catch_panic))
        .layer(from_fn_with_state(app.clone(), crate::remote_access::guard))
        .layer(from_fn_with_state(app.clone(), crate::app::gate))
        .layer(from_fn_with_state(app.clone(), crate::webui::web_ui))
        .layer(from_fn_with_state(
            app.clone(),
            crate::request_site::middleware,
        ))
        .layer(axum::middleware::from_fn(mark_vary))
        .layer(CompressionLayer::new().compress_when(CompressionPolicy))
        .layer(from_fn_with_state(app, crate::cors::cors))
        .layer(axum::middleware::from_fn(vary_accept_encoding))
}

/// A request-local adapter to the same router that serves external HTTP, used by Code Mode's opt-in `opencode://`
/// scheme. The handle is weakly registered with the backend so it does not create an App → Router → App cycle.
fn code_mode_api(router: Router, password: Option<String>) -> oc_tools::host::CodeModeApi {
    use base64::Engine as _;
    use futures::StreamExt as _;
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    use tower::ServiceExt as _;

    Arc::new(move |input: oc_tools::host::CodeModeApiRequest| {
        let router = router.clone();
        let password = password.clone();
        Box::pin(async move {
            let method = Method::from_bytes(input.method.as_bytes())
                .map_err(|error| format!("invalid method: {error}"))?;
            let uri = input
                .url
                .parse::<Uri>()
                .map_err(|error| format!("invalid URI: {error}"))?;
            let mut request = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::from(input.body))
                .map_err(|error| error.to_string())?;
            for (name, value) in input.headers {
                let name = axum::http::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|error| format!("invalid header name: {error}"))?;
                let value = HeaderValue::from_str(&value)
                    .map_err(|error| format!("invalid header value: {error}"))?;
                request.headers_mut().append(name, value);
            }
            let directory = utf8_percent_encode(&input.directory, NON_ALPHANUMERIC).to_string();
            request.headers_mut().insert(
                crate::location::DIRECTORY_HEADER,
                HeaderValue::from_str(&directory).map_err(|error| error.to_string())?,
            );
            if let Some(password) = password.filter(|password| !password.is_empty()) {
                let credential = format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD
                        .encode(format!("opencode:{password}"))
                );
                request.headers_mut().insert(
                    header::AUTHORIZATION,
                    HeaderValue::from_str(&credential).map_err(|error| error.to_string())?,
                );
            }
            let response = router
                .oneshot(request)
                .await
                .unwrap_or_else(|never| match never {});
            let status = response.status();
            let status_text = status.canonical_reason().unwrap_or_default().to_string();
            let headers = response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_ascii_lowercase(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect();
            let body = response
                .into_body()
                .into_data_stream()
                .map(|chunk| {
                    chunk
                        .map(|bytes| bytes.to_vec())
                        .map_err(|error| error.to_string())
                })
                .boxed();
            Ok(oc_tools::host::CodeModeApiResponse {
                status: status.as_u16(),
                status_text,
                headers,
                body,
            })
        })
    })
}

fn format_url(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

/// `connectionURLs`: wildcard binds report the loopback URL.
pub(crate) fn connection_urls(hostname: &str, port: u16) -> Vec<String> {
    match hostname {
        "0.0.0.0" => vec![format!("http://127.0.0.1:{port}")],
        "::" | "[::]" => vec![format!("http://[::1]:{port}")],
        h => vec![format_url(h, port)],
    }
}

async fn bind(hostname: &str, port: Option<u16>) -> anyhow::Result<TcpListener> {
    let host = hostname.trim_start_matches('[').trim_end_matches(']');
    if let Some(p) = port {
        return Ok(TcpListener::bind((host, p)).await?);
    }
    let mut p = DEFAULT_PORT;
    loop {
        match TcpListener::bind((host, p)).await {
            Ok(l) => return Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && p < u16::MAX => p += 1,
            Err(e) => return Err(e.into()),
        }
    }
}

/// Build the application state + router without binding (tests, embedding).
pub fn router(
    backend: Arc<dyn Backend>,
    opts: &ServerOptions,
) -> anyhow::Result<(Router, RouterHandle)> {
    let app = Arc::new(make_app(backend.clone(), opts)?);
    if opts.ready {
        app.set_status(Status::Ready);
    }
    let router = build_router(app.clone());
    let code_mode_api = code_mode_api(router.clone(), app.auth.password.clone());
    backend.set_code_mode_api(Arc::downgrade(&code_mode_api));
    Ok((
        router,
        RouterHandle {
            app,
            _code_mode_api: code_mode_api,
        },
    ))
}

/// Readiness control for a [`router`] built without [`serve`].
#[derive(Clone)]
pub struct RouterHandle {
    app: Arc<App>,
    _code_mode_api: oc_tools::host::CodeModeApi,
}

impl RouterHandle {
    pub fn set_ready(&self) {
        self.app.set_status(Status::Ready);
    }
    pub fn set_failed(&self) {
        self.app.set_status(Status::Failed);
    }
    pub fn set_stopping(&self) {
        self.app.set_status(Status::Stopping);
    }
    pub fn meta(&self) -> Arc<ServerMeta> {
        self.app.meta.clone()
    }
    /// Issue a pairing session token (as `/auth/connect` would).
    pub fn issue_session(&self) -> Option<String> {
        self.app.auth.issue_session()
    }
}

fn validate_auth_binding(hostname: &str, password: Option<&str>) -> anyhow::Result<()> {
    let authenticated = password.is_some_and(|password| !password.is_empty());
    if authenticated {
        return Ok(());
    }

    // Only literal loopback IPs are safe for unauthenticated mode. Hostnames such as
    // "localhost" are deliberately rejected because their resolution is environment-dependent.
    let host = hostname.trim_start_matches('[').trim_end_matches(']');
    let loopback = host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback());
    anyhow::ensure!(
        loopback,
        "Unauthenticated server binding is restricted to loopback addresses; configure a non-empty password to bind to {hostname}"
    );
    Ok(())
}

fn make_app(backend: Arc<dyn Backend>, opts: &ServerOptions) -> anyhow::Result<App> {
    validate_auth_binding(&opts.hostname, opts.password.as_deref())?;
    let version = if opts.version.is_empty() {
        "unknown".to_string()
    } else {
        opts.version.clone()
    };
    let mut meta = ServerMeta::new(version, opts.tmp_dir.clone());
    if let Some(cwd) = &opts.cwd {
        meta = meta.with_cwd(cwd.clone());
    }
    let web_ui = match &opts.web_ui {
        Some(WebUiSource::Path(p)) => Some(Arc::new(WebUi::load(p)?)),
        Some(WebUiSource::Loaded(ui)) => Some(ui.clone()),
        None => None,
    };
    let password = opts.password.clone().filter(|p| !p.is_empty());
    Ok(App::new(
        backend,
        Arc::new(meta),
        Auth::new(password),
        opts.cors.clone(),
        web_ui,
    ))
}

/// Bind the listener and start serving. The server answers immediately (readiness-gated:
/// `/api/info` 503 + `retry-after`, other routes 503 `{code}`) until [`RunningServer::set_ready`].
pub async fn serve(
    backend: Arc<dyn Backend>,
    opts: ServerOptions,
) -> anyhow::Result<RunningServer> {
    let app = Arc::new(make_app(backend.clone(), &opts)?);
    let listener = bind(&opts.hostname, opts.port).await?;
    let addr = listener.local_addr()?;
    let urls = connection_urls(&opts.hostname, addr.port());
    let url = format_url(
        opts.hostname.trim_start_matches('[').trim_end_matches(']'),
        addr.port(),
    );
    app.meta.set_urls(urls);
    if opts.ready {
        app.set_status(Status::Ready);
    }
    let router = build_router(app.clone());
    let code_mode_api = code_mode_api(router.clone(), app.auth.password.clone());
    backend.set_code_mode_api(Arc::downgrade(&code_mode_api));
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        // The peer address lets managed policy refuse requests from other machines (`remote_access`).
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        let result = axum::serve(listener, service)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
        if let Err(e) = result {
            tracing::error!(error = %e, "http server failed");
        }
    });
    tracing::info!(%url, "server listening");
    Ok(RunningServer {
        url,
        addr,
        app,
        _code_mode_api: code_mode_api,
        shutdown: Some(tx),
        task: Some(task),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt as _;

    #[derive(Default)]
    struct NoopBackend;

    #[async_trait::async_trait]
    impl crate::generated::ExperimentalBackend for NoopBackend {
        async fn experimental_machine_link_ws(
            &self,
            _ctx: &crate::context::RequestContext,
        ) -> Result<Box<dyn crate::backend::MachineLinkSession>, crate::error::ApiError> {
            panic!("machine-link WebSocket is not used by NoopBackend tests")
        }
    }

    #[async_trait::async_trait]
    impl crate::generated::SessionBackend for NoopBackend {}

    #[async_trait::async_trait]
    impl crate::generated::TerminalBackend for NoopBackend {}

    #[async_trait::async_trait]
    impl crate::generated::IntegrationBackend for NoopBackend {}

    #[async_trait::async_trait]
    impl crate::generated::WorkspaceBackend for NoopBackend {}

    #[async_trait::async_trait]
    impl crate::generated::SystemBackend for NoopBackend {}

    #[test]
    fn unauthenticated_binding_requires_literal_loopback_ip() {
        assert!(validate_auth_binding("127.0.0.1", None).is_ok());
        assert!(validate_auth_binding("::1", None).is_ok());
        assert!(validate_auth_binding("[::1]", Some("secret")).is_ok());
        assert!(validate_auth_binding("0.0.0.0", None).is_err());
        assert!(validate_auth_binding("::", None).is_err());
        assert!(validate_auth_binding("localhost", None).is_err());
        assert!(validate_auth_binding("192.168.1.10", Some("secret")).is_ok());
        assert!(validate_auth_binding("0.0.0.0", Some("secret")).is_ok());
        assert!(validate_auth_binding("127.0.0.1", Some("")).is_ok());
    }

    #[test]
    fn router_rejects_unauthenticated_non_loopback_binding() {
        let options = ServerOptions {
            hostname: "0.0.0.0".into(),
            ..ServerOptions::default()
        };
        assert!(router(Arc::new(NoopBackend), &options).is_err());
    }

    #[tokio::test]
    async fn serve_rejects_unauthenticated_non_loopback_before_binding() {
        let options = ServerOptions {
            hostname: "0.0.0.0".into(),
            ..ServerOptions::default()
        };
        assert!(serve(Arc::new(NoopBackend), options).await.is_err());
    }

    #[test]
    fn urls() {
        assert_eq!(
            connection_urls("127.0.0.1", 4096),
            vec!["http://127.0.0.1:4096"]
        );
        assert_eq!(connection_urls("0.0.0.0", 1), vec!["http://127.0.0.1:1"]);
        assert_eq!(connection_urls("::1", 2), vec!["http://[::1]:2"]);
        assert_eq!(connection_urls("::", 3), vec!["http://[::1]:3"]);
    }

    #[test]
    fn compressible_types() {
        assert!(compressible("application/json"));
        assert!(compressible("text/html; charset=utf-8"));
        assert!(compressible("application/problem+json"));
        assert!(!compressible("text/event-stream"));
        assert!(!compressible("image/png"));
        assert!(!compressible("application/octet-stream"));
    }

    #[tokio::test]
    async fn code_mode_api_uses_the_local_router_credentials_and_location() {
        let directory = tempfile::tempdir().unwrap();
        let options = ServerOptions {
            password: Some("inside-secret".into()),
            cwd: Some(directory.path().to_string_lossy().into_owned()),
            ready: true,
            ..ServerOptions::default()
        };
        let (_, handle) = router(Arc::new(NoopBackend), &options).unwrap();
        let response = (handle._code_mode_api)(oc_tools::host::CodeModeApiRequest {
            method: "GET".into(),
            url: "http://opencode.local/api/info".into(),
            directory: directory.path().to_string_lossy().into_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        })
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        let response_body = response.body.try_concat().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&response_body).unwrap();
        assert_eq!(body["version"], options.version);
    }

    #[tokio::test]
    async fn code_mode_api_passes_the_selected_location_to_the_local_router() {
        let app = Router::new().route(
            "/api/probe",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                axum::Json(serde_json::json!({
                    "directory": headers.get(crate::location::DIRECTORY_HEADER).and_then(|value| value.to_str().ok()),
                    "authorization": headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()),
                }))
            }),
        );
        let api = code_mode_api(app, Some("inside-secret".into()));
        let response = api(oc_tools::host::CodeModeApiRequest {
            method: "GET".into(),
            url: "http://opencode.local/api/probe".into(),
            directory: "/tmp/project with spaces".into(),
            headers: Vec::new(),
            body: Vec::new(),
        })
        .await
        .unwrap();
        let response_body = response.body.try_concat().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&response_body).unwrap();
        assert_eq!(body["directory"], "%2Ftmp%2Fproject%20with%20spaces");
        assert_eq!(
            body["authorization"],
            "Basic b3BlbmNvZGU6aW5zaWRlLXNlY3JldA=="
        );
    }

    #[tokio::test]
    async fn code_mode_api_returns_before_a_live_event_stream_finishes() {
        use futures::StreamExt as _;

        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let receiver = Arc::new(std::sync::Mutex::new(Some(receiver)));
        let route_receiver = receiver.clone();
        let app = Router::new().route(
            "/api/events",
            axum::routing::get(move || {
                let receiver = route_receiver.lock().unwrap().take().unwrap();
                async move {
                    let body = futures::stream::unfold(receiver, |mut receiver| async move {
                        receiver.recv().await.map(|chunk| {
                            (
                                Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)),
                                receiver,
                            )
                        })
                    });
                    Body::from_stream(body)
                }
            }),
        );
        let api = code_mode_api(app, None);
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            api(oc_tools::host::CodeModeApiRequest {
                method: "GET".into(),
                url: "http://opencode.local/api/events".into(),
                directory: "/tmp".into(),
                headers: Vec::new(),
                body: Vec::new(),
            }),
        )
        .await
        .expect("response headers should not wait for the body stream to finish")
        .unwrap();

        let mut body = response.body;
        sender.send(b"data: first\n\n".to_vec()).unwrap();
        assert_eq!(body.next().await.unwrap().unwrap(), b"data: first\n\n");
        sender.send(b"data: second\n\n".to_vec()).unwrap();
        assert_eq!(body.next().await.unwrap().unwrap(), b"data: second\n\n");
        drop(sender);
        assert!(body.next().await.is_none());
    }
}
