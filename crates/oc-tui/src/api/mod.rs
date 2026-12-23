//! HTTP client for the opencode v2 API (`packages/client`, generated promise client subset).

pub mod sse;
pub mod types;

mod automations;
mod catalogs;

pub use automations::AutomationInfo;
mod sessions;
mod workspace;

use base64::Engine;
use parking_lot::RwLock;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;

/// The experimental capability a client lists to read stored media as `media:<hash>` refs (`client/src/promise/media.ts`).
const CAPABILITIES_HEADER: &str = "X-OpenCode-Capabilities";
const MEDIA_URI_CAPABILITY: &str = "experimental-media-uri";

/// An error returned by the server (`{_tag, message, ...}`) or the transport.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub tag: String,
    pub message: String,
    pub body: Value,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

/// A server endpoint: base URL plus the basic-auth password (username `opencode`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub password: Option<String>,
}

/// The swappable part of a [`Client`]. Every clone shares it, so a managed-service reconnect
/// (`context/client.tsx`: `api = next.api; url = next.url`, new persistent PTY client) moves
/// all of them, the terminal websocket included, to the new endpoint at once.
struct Conn {
    http: reqwest::Client,
    base: String,
    auth: Option<String>,
}

impl Conn {
    fn new(base: &str, password: Option<&str>) -> Conn {
        // A remote https server gets the same certificate trust as provider requests.
        let builder = if base.starts_with("https:") {
            oc_util::http::client_builder()
        } else {
            reqwest::Client::builder()
        };
        let http = builder.build().unwrap_or_default();
        let auth = password.filter(|p| !p.is_empty()).map(|p| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("opencode:{p}"))
            )
        });
        Conn {
            http,
            base: base.trim_end_matches('/').to_string(),
            auth,
        }
    }
}

#[derive(Clone)]
pub struct Client {
    conn: Arc<RwLock<Conn>>,
    /// Default location directory (`x-opencode-directory` / `location[directory]`).
    pub directory: String,
}

impl Client {
    pub fn new(base: &str, password: Option<&str>, directory: &str) -> Client {
        Client {
            conn: Arc::new(RwLock::new(Conn::new(base, password))),
            directory: directory.to_string(),
        }
    }

    fn conn(&self) -> parking_lot::RwLockReadGuard<'_, Conn> {
        self.conn.read()
    }

    /// Point this client and every clone of it at another server.
    pub fn set_endpoint(&self, endpoint: &Endpoint) {
        let next = Conn::new(&endpoint.url, endpoint.password.as_deref());
        *self.conn.write() = next;
    }

    /// Current server base URL (no trailing slash).
    pub fn base(&self) -> String {
        self.conn().base.clone()
    }

    pub fn http(&self) -> reqwest::Client {
        self.conn().http.clone()
    }

    pub fn auth_header(&self) -> Option<String> {
        self.conn().auth.clone()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let conn = self.conn();
        let mut r = conn.http.request(method, format!("{}{}", conn.base, path));
        if let Some(a) = &conn.auth {
            r = r.header("authorization", a);
        }
        r
    }

    async fn send(&self, r: reqwest::RequestBuilder) -> anyhow::Result<reqwest::Response> {
        let resp = r.send().await?;
        let status = resp.status();
        // Never log URLs, query parameters, authorization headers, or request bodies.
        // A 503 can be a transient managed-service readiness response, not an LLM failure.
        let route = if resp.url().path() == "/api/info" {
            "api.info"
        } else {
            "other"
        };
        if status.is_success() {
            return Ok(resp);
        }
        let text = resp.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let tag = body
            .get("_tag")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let message = body
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                body.pointer("/data/message")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| {
                if text.is_empty() {
                    format!("Request failed with status {}", status.as_u16())
                } else {
                    text.clone()
                }
            });
        let message = readiness_message(status.as_u16(), &body).unwrap_or(message);
        if status.as_u16() == 503 {
            // Log only a fixed allowlisted state: arbitrary server text may contain secrets.
            let state = readiness_log_state(&body);
            tracing::warn!(route, state, "OpenCode API returned service unavailable");
        }
        Err(ApiError {
            status: status.as_u16(),
            tag,
            message,
            body,
        }
        .into())
    }

    async fn json<T: DeserializeOwned>(&self, r: reqwest::RequestBuilder) -> anyhow::Result<T> {
        let resp = self.send(r).await?;
        Ok(resp.json::<T>().await?)
    }

    async fn empty(&self, r: reqwest::RequestBuilder) -> anyhow::Result<()> {
        self.send(r).await?;
        Ok(())
    }

    fn loc(&self, r: reqwest::RequestBuilder, dir: Option<&str>) -> reqwest::RequestBuilder {
        r.query(&[("location[directory]", dir.unwrap_or(&self.directory))])
    }

    // ---- location ----------------------------------------------------------
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `errorMessage(err)`: the human message of an error.
/// `isSessionNotFoundError`: the session ID of a `SessionNotFoundError` answer.
pub fn session_not_found(e: &anyhow::Error) -> Option<String> {
    let api = e.downcast_ref::<ApiError>()?;
    (api.tag == "SessionNotFoundError")
        .then(|| {
            api.body
                .get("sessionID")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string()
        })
        .filter(|s| !s.is_empty())
}

pub fn error_message(e: &anyhow::Error) -> String {
    if let Some(api) = e.downcast_ref::<ApiError>() {
        return api.message.clone();
    }
    e.to_string()
}

/// Distinguish managed-service transitions from provider failures without retrying mutations.
fn readiness_message(status: u16, body: &Value) -> Option<String> {
    if status != 503 {
        return None;
    }
    match body.get("code").and_then(Value::as_str) {
        Some("service_starting") => {
            Some("OpenCode service is starting. Please retry shortly.".into())
        }
        Some("service_stopping") => {
            Some("OpenCode service is restarting. Please retry shortly.".into())
        }
        Some("service_failed") => {
            Some("OpenCode background service failed to start. Check service logs.".into())
        }
        _ => None,
    }
}

fn readiness_log_state(body: &Value) -> &'static str {
    match body.get("code").and_then(Value::as_str) {
        Some("service_starting") => "service_starting",
        Some("service_stopping") => "service_stopping",
        Some("service_failed") => "service_failed",
        _ => "other",
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;

    #[test]
    fn readiness_codes_are_not_mistaken_for_provider_errors() {
        assert!(
            readiness_message(503, &serde_json::json!({"code":"service_starting"}))
                .unwrap()
                .contains("starting")
        );
        assert!(
            readiness_message(503, &serde_json::json!({"code":"service_stopping"}))
                .unwrap()
                .contains("restarting")
        );
        assert!(
            readiness_message(503, &serde_json::json!({"code":"service_failed"}))
                .unwrap()
                .contains("failed")
        );
        assert!(readiness_message(503, &serde_json::json!({"code":"upstream_error"})).is_none());
        assert!(readiness_message(200, &serde_json::json!({"code":"service_starting"})).is_none());
        assert_eq!(
            readiness_log_state(&serde_json::json!({"code":"unknown","message":"private detail"})),
            "other"
        );
    }

    #[tokio::test]
    async fn service_503_does_not_replay_prompt_or_echo_server_body() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let server = tokio::spawn(async move {
            while let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await
            {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await.unwrap();
                let body = r#"{"code":"service_starting","message":"private server detail"}"#;
                let response = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let client = Client::new(&format!("http://{address}"), None, "/work/project");
        let error = client
            .prompt(
                "ses_test",
                serde_json::json!({"parts":[{"type":"text","text":"keep this session"}]}),
            )
            .await
            .unwrap_err();
        server.await.unwrap();

        assert_eq!(
            error_message(&error),
            "OpenCode service is starting. Please retry shortly."
        );
        assert!(!error_message(&error).contains("private server detail"));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the prompt must not be replayed"
        );
    }
}
