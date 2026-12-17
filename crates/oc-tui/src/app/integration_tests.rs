//! `/connect` (`component/dialog-integration.tsx`): upstream's `integration-options`,
//! `connected-provider` and `dialog-integration` tests, plus render and flow checks against a mock
//! server (checked against the 2.1.4 build at 100x30 and 56x24).
use super::tests::{app, render};
use super::*;
use crate::keymap::Stroke;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::integration::*;

mod more;
mod more2;
mod more3;
fn integration(id: &str, name: &str, extra: Value) -> Value {
    let mut v = json!({ "id": id, "name": name, "methods": [], "connections": [] });
    for (k, x) in extra.as_object().cloned().unwrap_or_default() {
        v[k] = x;
    }
    v
}

fn frame(a: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    term.backend().buffer().clone()
}

/// Option titles of the top select dialog.
fn titles(a: &App) -> Vec<String> {
    match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Select(s)) => {
            s.options.iter().map(|o| o.title.clone()).collect()
        }
        _ => vec![],
    }
}

/// Description and body lines of the top prompt or text dialog.
fn texts(a: &App) -> String {
    match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Prompt(p)) => p
            .description
            .iter()
            .map(|(t, _)| t.clone())
            .collect::<Vec<_>>()
            .join("\n"),
        Some(crate::ui::dialog::Body::Text(t)) => t
            .lines
            .iter()
            .map(|l| l.text())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn ids(list: &[Value]) -> Vec<String> {
    list.iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

// ---- rendering --------------------------------------------------------------------------------
fn openai_with_accounts() -> Value {
    json!({
        "id": "openai", "name": "OpenAI",
        "methods": [{ "type": "key", "label": "API key" }],
        "connections": [
            { "type": "credential", "method": "key", "id": "cred_personal", "label": "Personal" },
            { "type": "credential", "method": "key", "id": "cred_work", "label": "Work" },
            { "type": "env", "name": "OPENAI_API_KEY" },
        ],
    })
}

fn catalog() -> Vec<Value> {
    vec![
        json!({ "id": "anthropic", "name": "Anthropic", "methods": [{ "type": "key" }, { "type": "env", "names": ["ANTHROPIC_API_KEY"] }], "connections": [] }),
        json!({ "id": "302ai", "name": "302.AI", "methods": [{ "type": "key" }], "connections": [] }),
        json!({ "id": "envonly", "name": "Env Only", "methods": [{ "type": "env", "names": ["ENV_ONLY_KEY"] }], "connections": [] }),
        json!({ "id": "opencode", "name": "OpenCode Console", "methods": [{ "type": "key", "label": "API key (service account)" }, { "type": "oauth", "id": "device", "label": "OpenCode Console account" }], "connections": [] }),
        json!({ "id": "xai", "name": "xAI", "methods": [{ "type": "key" }], "connections": [{ "type": "env", "name": "XAI_API_KEY" }] }),
        json!({ "id": "google", "name": "Google", "methods": [{ "type": "key" }], "connections": [{ "type": "credential", "method": "key", "id": "cred_g", "label": "Google", "status": { "message": "expired" } }] }),
    ]
}

fn col(line: &str, needle: &str) -> usize {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {line:?}"));
    crate::util::locale::width(&line[..byte])
}

/// The cells of a row under a medium dialog (x = 20..80 at 100 columns), trimmed.
fn inner(line: &str) -> String {
    line.chars()
        .skip(20)
        .take(60)
        .collect::<String>()
        .trim()
        .to_string()
}

fn row<'a>(lines: &'a [String], needle: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(needle))
        .map(|s| s.as_str())
        .unwrap_or_else(|| panic!("no row with {needle:?}:\n{}", lines.join("\n")))
}

// ---- dialog-integration.test.tsx (2.2.5) ------------------------------------------------------
fn menu_catalog() -> Vec<Value> {
    vec![
        json!({ "id": "openai", "name": "OpenAI", "methods": [{ "type": "key", "label": "API key" }], "connections": [] }),
        json!({ "id": "linear", "name": "Linear", "methods": [{ "type": "oauth", "id": "mcp", "label": "Sign in" }], "connections": [], "metadata": { "source": "mcp" } }),
    ]
}

// ---- flows against a mock server --------------------------------------------------------------
#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    query: String,
    body: Value,
}

#[derive(Default)]
struct MockState {
    accounts: Vec<Value>,
    form: Option<Value>,
    log: Vec<Req>,
    /// Statuses handed out by the OAuth status route, in order (the last repeats).
    oauth: Vec<Value>,
    oauth_mode: String,
    /// The OAuth attempt accepts a pasted redirect URL (`paste: true`, 2.2.7).
    paste: bool,
    command: Vec<Value>,
    reads: std::collections::HashMap<String, usize>,
}

type Shared = Arc<Mutex<MockState>>;

fn openai(state: &MockState) -> Value {
    let mut connections = state.accounts.clone();
    connections.push(json!({ "type": "env", "name": "OPENAI_API_KEY" }));
    let mut key = json!({ "type": "key", "label": "API key" });
    if let Some(f) = &state.form {
        key["form"] = f.clone();
    }
    json!([
        { "id": "openai", "name": "OpenAI", "methods": [key], "connections": connections },
        { "id": "device", "name": "Device", "methods": [{ "type": "oauth", "id": "device", "label": "Device login" }], "connections": [] },
        { "id": "paste", "name": "Paste", "methods": [{ "type": "oauth", "id": "paste", "label": "Paste a code" }], "connections": [] },
        { "id": "cmd", "name": "Cmd", "methods": [{ "type": "command", "id": "login", "label": "Log in", "command": ["true"] }], "connections": [] },
    ])
}

fn route(state: &Shared, method: &str, path: &str, query: &str, body: Value) -> (u16, Value) {
    let mut s = state.lock().unwrap();
    let envelope = |data: Value| json!({ "location": { "directory": "/work/proj" }, "data": data });
    s.log.push(Req {
        method: method.into(),
        path: path.into(),
        query: query.into(),
        body: body.clone(),
    });
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["api", "integration"]) => {
            *s.reads.entry("integration".into()).or_default() += 1;
            (200, envelope(openai(&s)))
        }
        ("GET", ["api", "model"]) | ("GET", ["api", "provider"]) => {
            *s.reads.entry(parts[1].to_string()).or_default() += 1;
            (200, envelope(json!([])))
        }
        ("POST", ["api", "integration", _, "connect", "key"]) => (204, Value::Null),
        ("POST", ["api", "integration", id, "connect", "oauth"]) => {
            let mut attempt = json!({ "attemptID": "att_1", "url": format!("https://example.test/{id}"), "instructions": "Enter code: ABCD-12345", "mode": s.oauth_mode, "time": { "created": 1, "expires": 2 } });
            if s.paste {
                attempt["paste"] = json!(true);
            }
            (200, envelope(attempt))
        }
        ("GET", ["api", "integration", _, "connect", "oauth", _]) => {
            let next = if s.oauth.len() > 1 {
                s.oauth.remove(0)
            } else {
                s.oauth
                    .first()
                    .cloned()
                    .unwrap_or(json!({ "status": "pending" }))
            };
            (200, envelope(next))
        }
        ("DELETE", ["api", "integration", _, "connect", ..]) => (204, Value::Null),
        ("POST", ["api", "integration", _, "connect", "oauth", _, "complete"]) => {
            if body["code"] == "bad" {
                (
                    400,
                    json!({ "_tag": "InvalidRequestError", "message": "Authentication failed" }),
                )
            } else {
                (204, Value::Null)
            }
        }
        ("POST", ["api", "integration", _, "connect", "command"]) => (
            200,
            envelope(json!({ "attemptID": "cmd_1", "time": { "created": 1, "expires": 2 } })),
        ),
        ("GET", ["api", "integration", _, "connect", "command", _]) => {
            let next = if s.command.len() > 1 {
                s.command.remove(0)
            } else {
                s.command
                    .first()
                    .cloned()
                    .unwrap_or(json!({ "status": "pending" }))
            };
            (200, envelope(next))
        }
        ("POST", ["api", "credential", id, "activate"]) => {
            let id = id.to_string();
            if let Some(i) = s.accounts.iter().position(|a| a["id"] == id.as_str()) {
                let a = s.accounts.remove(i);
                s.accounts.insert(0, a);
            }
            (204, Value::Null)
        }
        ("PATCH", ["api", "credential", id]) => {
            let id = id.to_string();
            for a in s.accounts.iter_mut().filter(|a| a["id"] == id.as_str()) {
                a["label"] = body["label"].clone();
            }
            (204, Value::Null)
        }
        ("DELETE", ["api", "credential", id]) => {
            let id = id.to_string();
            s.accounts.retain(|a| a["id"] != id.as_str());
            (204, Value::Null)
        }
        ("POST", ["api", "experimental", "job", _, "cancel"]) => (204, Value::Null),
        _ => (
            404,
            json!({ "_tag": "NotFound", "message": format!("no route {method} {path}") }),
        ),
    }
}

async fn serve(state: Shared) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let state = state.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 8192];
                let (head, body) = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        while buf.len() < end + 4 + len {
                            let n = sock.read(&mut chunk).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..n]);
                        }
                        break (head, buf[end + 4..].to_vec());
                    }
                };
                let line = head.lines().next().unwrap_or("").to_string();
                let mut it = line.split(' ');
                let method = it.next().unwrap_or("").to_string();
                let target = it.next().unwrap_or("").to_string();
                let (path, query) = target
                    .split_once('?')
                    .map(|(p, q)| (p.to_string(), q.to_string()))
                    .unwrap_or((target, String::new()));
                let path = path.replace("%2F", "/");
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (status, out) = route(&state, &method, &path, &query, body);
                let text = if out.is_null() {
                    String::new()
                } else {
                    out.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    url
}

/// Apply queued results until `done` holds (or the timeout passes).
async fn drive_until(
    a: &mut App,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppMsg>,
    ms: u64,
    done: impl Fn(&App) -> bool,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(ms);
    while !done(a) {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(AppMsg::Apply(f))) => f(a),
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

async fn flow_app(state: &Shared) -> (App, tokio::sync::mpsc::UnboundedReceiver<AppMsg>) {
    let url = serve(state.clone()).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    let list = a.client.integrations(Some("/work/proj")).await.unwrap();
    a.store.location_mut("/work/proj").integrations = Some(list);
    state.lock().unwrap().reads.clear();
    (a, rx)
}

fn accounts() -> Vec<Value> {
    vec![
        json!({ "type": "credential", "method": "key", "id": "cred_personal", "label": "Personal" }),
        json!({ "type": "credential", "method": "key", "id": "cred_work", "label": "Work" }),
    ]
}

fn requests(state: &Shared) -> Vec<(String, String)> {
    state
        .lock()
        .unwrap()
        .log
        .iter()
        .filter(|r| {
            !(r.method == "GET"
                && matches!(
                    r.path.as_str(),
                    "/api/integration" | "/api/model" | "/api/provider"
                ))
        })
        .map(|r| (r.method.clone(), r.path.clone()))
        .collect()
}

fn event(kind: &str, data: Value) -> Event {
    Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 1,
        kind: kind.into(),
        data,
        location: Some(LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        }),
        ..Default::default()
    }
}
