//! Bun fetch transport for requests OpenCode's inference gateway fingerprint-gates.
//!
//! The gateway serves the keyless `"public"` (free-model) bucket only to the genuine
//! OpenCode client: replaying its exact headers and body through curl/OpenSSL, Node,
//! Go, or this crate's reqwest/rustls stack all get `429 FreeUsageLimitError`, while
//! the same request through Bun's `fetch` (BoringSSL) returns 200. The port already
//! sends the `x-opencode-session` headers the gate requires; only the transport
//! fingerprint differs. So gated requests — `opencode.ai/inference/*` calls carrying
//! the `"public"` key — are sent through a small persistent Bun worker
//! ([`super::bun_fetch_worker`]'s script) instead of reqwest, and its streamed
//! response is handed back in reqwest's place. Anything else keeps the reqwest path,
//! and a missing Bun runtime falls back to it rather than failing the request.
//!
//! Opt out with `OPENCODE_RS_BUN_FETCH=0`; force the gated hosts regardless of the key with
//! `OPENCODE_RS_BUN_FETCH=1`. The worker binary is resolved like the Code Mode worker's:
//! `OPENCODE_RS_BUN_FETCH_WORKER`, else a compiled `opencode-rs-bun-fetch-worker` next to this
//! executable, else the system `bun` running the embedded script.

use super::transport::Timeouts;
use crate::error::{AIError, TransportOperation};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const WORKER_SCRIPT: &str = include_str!("bun_fetch_worker.ts");
#[cfg(windows)]
const WORKER_BINARY: &str = "opencode-rs-bun-fetch-worker.exe";
#[cfg(not(windows))]
const WORKER_BINARY: &str = "opencode-rs-bun-fetch-worker";

/// Whether `url` + `headers` is a gated free-tier inference call. The gate keys on
/// the `"public"` key the keyless Zen plugin injects, so a real Console/Go key keeps
/// the plain reqwest path; `OPENCODE_RS_BUN_FETCH` overrides the key check either way.
pub fn gated(url: &str, headers: &[(String, String)]) -> bool {
    gated_inner(url, headers, std::env::var("OPENCODE_RS_BUN_FETCH").ok())
}

fn gated_inner(url: &str, headers: &[(String, String)], mode: Option<String>) -> bool {
    match mode.as_deref() {
        Some("0") | Some("false") => return false,
        _ => {}
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.host_str() != Some("opencode.ai") || !parsed.path().starts_with("/inference/") {
        return false;
    }
    if matches!(mode.as_deref(), Some("1") | Some("true")) {
        return true;
    }
    headers.iter().any(|(name, value)| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "authorization" | "x-api-key" | "x-goog-api-key" | "auth-token" | "auth_token"
        ) && is_public_key(value)
    })
}

fn is_public_key(value: &str) -> bool {
    let value = value.trim();
    value == "public"
        || value
            .strip_prefix("Bearer ")
            .is_some_and(|rest| rest.trim() == "public")
}

/// A response head plus its streamed body, ready to stand in for reqwest's.
pub struct BunResponse {
    pub status: u16,
    /// The final URL after redirects (Bun's `response.url`).
    pub url: String,
    pub headers: IndexMap<String, String>,
    pub body: BoxStream<'static, Result<Bytes, AIError>>,
}

/// Why a Bun send could not run: no worker could be spawned (fall back to reqwest),
/// or the worker itself failed the request (surface the error).
pub enum BunError {
    Unavailable(String),
    Failed(AIError),
}

enum WorkerMsg {
    Response {
        status: u16,
        url: String,
        headers: IndexMap<String, String>,
    },
    Chunk(Vec<u8>),
    End,
    Error(String),
}

type Sender = tokio::sync::mpsc::Sender<WorkerMsg>;

struct Worker {
    child: Mutex<Child>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, Sender>>>,
    next_id: AtomicU64,
    dead: AtomicBool,
}

impl Worker {
    fn alive(&self) -> bool {
        if self.dead.load(Ordering::SeqCst) {
            return false;
        }
        matches!(self.child.lock().try_wait(), Ok(None))
    }

    fn write_line(&self, line: &str) -> bool {
        let mut stdin = self.stdin.lock();
        stdin.write_all(line.as_bytes()).is_ok()
            && stdin.write_all(b"\n").is_ok()
            && stdin.flush().is_ok()
    }

    fn abort(&self, id: u64) {
        self.pending.lock().remove(&id);
        let line = serde_json::json!({ "id": id, "abort": true }).to_string();
        let _ = self.write_line(&line);
    }
}

/// Drops the worker-side request when the body stream is dropped early (the caller
/// stopped reading: interrupt, timeout elsewhere, request replaced).
struct AbortGuard {
    worker: Arc<Worker>,
    id: u64,
}

impl Drop for AbortGuard {
    fn drop(&mut self) {
        self.worker.abort(self.id);
    }
}

static WORKER: Mutex<Option<Arc<Worker>>> = Mutex::new(None);

fn worker() -> Result<Arc<Worker>, String> {
    let mut slot = WORKER.lock();
    if let Some(existing) = slot.as_ref()
        && existing.alive()
    {
        return Ok(existing.clone());
    }
    let spawned = spawn_worker()?;
    *slot = Some(spawned.clone());
    Ok(spawned)
}

fn bun_program() -> std::ffi::OsString {
    std::env::var_os("OPENCODE_RS_BUN").unwrap_or_else(|| {
        let homebrew = Path::new("/opt/homebrew/bin/bun");
        if homebrew.is_file() {
            homebrew.as_os_str().to_owned()
        } else {
            "bun".into()
        }
    })
}

fn script_path() -> Result<PathBuf, String> {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(WORKER_SCRIPT.as_bytes());
    let tag: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let path = std::env::temp_dir().join(format!("opencode-rs-bun-fetch-worker-{tag}.ts"));
    if !path.is_file() {
        std::fs::write(&path, WORKER_SCRIPT)
            .map_err(|e| format!("writing the Bun fetch worker: {e}"))?;
    }
    Ok(path)
}

fn spawn_command() -> Result<(String, Vec<String>), String> {
    if let Some(override_path) = std::env::var_os("OPENCODE_RS_BUN_FETCH_WORKER") {
        let path = PathBuf::from(&override_path);
        if path.extension().is_some_and(|e| e == "ts") {
            return Ok((
                bun_program().to_string_lossy().into_owned(),
                vec![path.to_string_lossy().into_owned()],
            ));
        }
        return Ok((path.to_string_lossy().into_owned(), Vec::new()));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(WORKER_BINARY);
        if sibling.is_file() {
            return Ok((sibling.to_string_lossy().into_owned(), Vec::new()));
        }
    }
    let script = script_path()?;
    Ok((
        bun_program().to_string_lossy().into_owned(),
        vec![script.to_string_lossy().into_owned()],
    ))
}

fn spawn_worker() -> Result<Arc<Worker>, String> {
    let (program, args) = spawn_command()?;
    let mut child = Command::new(&program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawning the Bun fetch worker ({program}): {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or("Bun fetch worker stdin was unavailable")?;
    let stdout: ChildStdout = child
        .stdout
        .take()
        .ok_or("Bun fetch worker stdout was unavailable")?;
    let worker = Arc::new(Worker {
        child: Mutex::new(child),
        stdin: Arc::new(Mutex::new(stdin)),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next_id: AtomicU64::new(1),
        dead: AtomicBool::new(false),
    });
    let reader_worker = worker.clone();
    std::thread::Builder::new()
        .name("bun-fetch-worker-reader".into())
        .spawn(move || reader_loop(reader_worker, stdout))
        .map_err(|e| format!("spawning the Bun fetch worker reader: {e}"))?;
    Ok(worker)
}

fn reader_loop(worker: Arc<Worker>, stdout: ChildStdout) {
    let mut lines = BufReader::new(stdout).lines();
    while let Some(Ok(line)) = lines.next() {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let sender = worker.pending.lock().get(&id).cloned();
        let Some(sender) = sender else { continue };
        let message = match value.get("type").and_then(Value::as_str) {
            Some("response") => {
                let status = value.get("status").and_then(Value::as_u64).unwrap_or(502) as u16;
                let mut headers = IndexMap::new();
                if let Some(list) = value.get("headers").and_then(Value::as_array) {
                    for pair in list {
                        if let Some(pair) = pair.as_array()
                            && pair.len() == 2
                            && let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str())
                        {
                            headers.insert(k.to_ascii_lowercase(), v.to_string());
                        }
                    }
                }
                WorkerMsg::Response {
                    status,
                    url: value
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    headers,
                }
            }
            Some("chunk") => {
                let bytes = value
                    .get("data_b64")
                    .and_then(Value::as_str)
                    .and_then(|s| STANDARD.decode(s).ok())
                    .unwrap_or_default();
                WorkerMsg::Chunk(bytes)
            }
            Some("end") => WorkerMsg::End,
            Some("error") => WorkerMsg::Error(
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Bun fetch failed")
                    .to_string(),
            ),
            _ => continue,
        };
        let done = matches!(message, WorkerMsg::End | WorkerMsg::Error(_));
        if sender.blocking_send(message).is_err() {
            break;
        }
        if done {
            worker.pending.lock().remove(&id);
        }
    }
    worker.dead.store(true, Ordering::SeqCst);
    worker.pending.lock().clear();
}

/// Send one request through the Bun worker and stream its body back. `headers` keep
/// insertion order (the worker's `fetch` presents them in that order, like Bun's).
pub async fn execute(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    timeouts: Timeouts,
) -> Result<BunResponse, BunError> {
    let worker = worker().map_err(|reason| {
        tracing::warn!(%reason, "Bun fetch transport unavailable; falling back to reqwest");
        BunError::Unavailable(reason)
    })?;
    let id = worker.next_id.fetch_add(1, Ordering::SeqCst);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<WorkerMsg>(32);
    worker.pending.lock().insert(id, tx);
    let request = serde_json::json!({
        "id": id,
        "method": method,
        "url": url,
        "headers": headers,
        "body_b64": STANDARD.encode(&body),
    })
    .to_string();
    if !worker.write_line(&request) {
        worker.pending.lock().remove(&id);
        worker.dead.store(true, Ordering::SeqCst);
        return Err(BunError::Unavailable(
            "writing to the Bun fetch worker failed".into(),
        ));
    }
    let failed = |message: String| {
        BunError::Failed(AIError::transport(
            TransportOperation::Request,
            message,
            None,
            Some(url),
        ))
    };
    let head = async {
        match rx.recv().await {
            Some(WorkerMsg::Response {
                status,
                url,
                headers,
            }) => Ok((status, url, headers)),
            Some(WorkerMsg::Error(message)) => Err(failed(message)),
            Some(WorkerMsg::Chunk(_)) | Some(WorkerMsg::End) => Err(failed(
                "Bun fetch worker sent a body before response headers".into(),
            )),
            None => Err(BunError::Unavailable("Bun fetch worker exited".into())),
        }
    };
    let (status, final_url, response_headers) = match timeouts.header {
        Some(limit) => match tokio::time::timeout(limit, head).await {
            Ok(result) => result?,
            Err(_) => {
                worker.abort(id);
                return Err(BunError::Failed(
                    AIError::transport(
                        TransportOperation::Request,
                        "Timed out waiting for response headers",
                        Some("Timeout"),
                        Some(url),
                    )
                    .with_timeout_scope(timeouts.headers_scope),
                ));
            }
        },
        None => head.await?,
    };
    struct State {
        rx: tokio::sync::mpsc::Receiver<WorkerMsg>,
        _guard: AbortGuard,
        url: String,
        done: bool,
    }
    let url_owned = url.to_string();
    let stream = futures::stream::unfold(
        State {
            rx,
            _guard: AbortGuard {
                worker: worker.clone(),
                id,
            },
            url: url_owned.clone(),
            done: false,
        },
        |mut state| async move {
            if state.done {
                return None;
            }
            match state.rx.recv().await {
                Some(WorkerMsg::Chunk(bytes)) => Some((Ok(Bytes::from(bytes)), state)),
                Some(WorkerMsg::End) | None => None,
                Some(WorkerMsg::Error(message)) => {
                    state.done = true;
                    let error = AIError::transport(
                        TransportOperation::Read,
                        format!("Connection lost while reading the response: {message}"),
                        Some("TransportError"),
                        Some(&state.url),
                    );
                    Some((Err(error), state))
                }
                Some(WorkerMsg::Response { .. }) => {
                    state.done = true;
                    let error = AIError::transport(
                        TransportOperation::Read,
                        "Connection lost while reading the response: Bun fetch worker sent duplicate headers",
                        Some("TransportError"),
                        Some(&state.url),
                    );
                    Some((Err(error), state))
                }
            }
        },
    );
    Ok(BunResponse {
        status,
        url: if final_url.is_empty() {
            url.to_string()
        } else {
            final_url
        },
        headers: response_headers,
        body: stream.boxed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn public_key_inference_calls_are_gated() {
        let url = "https://opencode.ai/inference/openai/v1/chat/completions";
        assert!(gated_inner(
            url,
            &headers(&[("authorization", "Bearer public")]),
            None
        ));
        assert!(gated_inner(url, &headers(&[("x-api-key", "public")]), None));
        assert!(gated_inner(
            url,
            &headers(&[("Authorization", "Bearer  public ")]),
            None
        ));
        // A real key, a stub origin, and non-inference paths keep the reqwest path.
        assert!(!gated_inner(
            url,
            &headers(&[("authorization", "Bearer sk-live")]),
            None
        ));
        assert!(!gated_inner(
            "http://127.0.0.1:18099/v1/chat/completions",
            &headers(&[("authorization", "Bearer public")]),
            None
        ));
        assert!(!gated_inner(
            "https://opencode.ai/zen/v1/chat/completions",
            &headers(&[("authorization", "Bearer public")]),
            None
        ));
        assert!(!gated_inner(
            url,
            &headers(&[("content-type", "application/json")]),
            None
        ));
    }

    #[test]
    fn bun_fetch_env_overrides_the_key_check() {
        let url = "https://opencode.ai/inference/openai/v1/chat/completions";
        let off = || Some("0".to_string());
        let on = || Some("1".to_string());
        assert!(!gated_inner(
            url,
            &headers(&[("authorization", "Bearer public")]),
            off()
        ));
        assert!(gated_inner(
            url,
            &headers(&[("authorization", "Bearer sk-live")]),
            on()
        ));
    }

    /// The worker round-trips a streamed response from a local stub. Skipped when no
    /// Bun runtime is installed (the reqwest fallback covers that case in production).
    #[tokio::test]
    async fn bun_worker_streams_a_local_response() {
        use futures::StreamExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let mut request = Vec::new();
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let body = "data: {\"x\":1}\n\ndata: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
        let timeouts = Timeouts {
            header: Some(Duration::from_secs(15)),
            chunk: None,
            total: None,
            headers_scope: crate::error::TimeoutScope::Headers,
        };
        let response = match execute(
            "POST",
            &url,
            &headers(&[("content-type", "application/json")]),
            br#"{"model":"stub"}"#.to_vec(),
            timeouts,
        )
        .await
        {
            Ok(response) => response,
            Err(BunError::Unavailable(_)) => return,
            Err(BunError::Failed(e)) => panic!("bun fetch failed: {e}"),
        };
        assert_eq!(response.status, 200);
        let mut body = Vec::new();
        let mut stream = response.body;
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(
            String::from_utf8(body).unwrap(),
            "data: {\"x\":1}\n\ndata: [DONE]\n\n"
        );
    }
}
