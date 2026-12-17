//! The 2.2.7 catch-up of the terminal UI: Ctrl+Z with dialogs and forms (#62118), the clipboard read error
//! (#61094), keypad keys (#59770), the model picker (#62244, #62927), exports in the working directory (#62253),
//! the open menu's exact-ID lookup and archived sessions (#62262, #61270), dialog buttons (#62906), the toast over
//! the cursor (#60249), delivered pending prompts (#61679), message spacing (#62104) and "Scroll on send".
//! Server flows run against a small mock server that logs every request with its query.
use super::*;
use crate::keymap::{Match, Stroke};
use crate::ui::dialog::{Body, Dialog, DialogHit};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseEvent, MouseEventKind,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::tests::{app, render, session};

mod more;
pub(super) type Handler = Arc<dyn Fn(&str, &str) -> (u16, Value) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Log(Arc<Mutex<Vec<(String, String)>>>);

impl Log {
    /// `METHOD path?query` of every request.
    pub(super) fn calls(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(m, t)| format!("{m} {t}"))
            .collect()
    }
}

/// A one-request-per-connection HTTP server answering with `route(method, path)`.
pub(super) async fn serve(route: Handler, log: Log) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (route, log) = (route.clone(), log.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 8192];
                let head = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break String::from_utf8_lossy(&buf[..end]).to_string();
                    }
                };
                let line = head.lines().next().unwrap_or("").to_string();
                let mut it = line.split(' ');
                let method = it.next().unwrap_or("").to_string();
                let target = it.next().unwrap_or("").to_string();
                let path = target.split('?').next().unwrap_or("").to_string();
                log.0.lock().unwrap().push((method.clone(), target));
                let (status, out) = route(&method, &path);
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

pub(super) async fn flow(
    route: Handler,
) -> (App, tokio::sync::mpsc::UnboundedReceiver<AppMsg>, Log) {
    let log = Log::default();
    let url = serve(route, log.clone()).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    (a, rx, log)
}

pub(super) async fn drive_until(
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

fn info(id: &str, title: &str, updated: i64) -> Value {
    json!({ "id": id, "projectID": "prj_1", "title": title, "location": { "directory": "/work/proj" }, "time": { "created": updated, "updated": updated } })
}

fn titles(a: &mut App) -> Vec<String> {
    a.dialogs
        .last_mut()
        .and_then(|d| d.sel())
        .map(|s| {
            s.visible()
                .iter()
                .map(|i| s.options[*i].title.clone())
                .collect()
        })
        .unwrap_or_default()
}

// ---- #62262, #61270: the open menu --------------------------------------------------------------------------------
const CHILD: &str = "ses_0123456789abcdefghijklmnop";
const ARCHIVED: &str = "ses_ABCDEFGHIJKLMNOPQRSTUVWXYZ";

fn open_routes() -> Handler {
    Arc::new(|method: &str, path: &str| match (method, path) {
        ("GET", "/api/session") => (
            200,
            json!({ "data": [info("ses_recent", "Recent work", 5)], "cursor": {} }),
        ),
        ("GET", p) if p == format!("/api/session/{CHILD}") => {
            let mut s = info(CHILD, "Child task", 4);
            s["parentID"] = json!("ses_parent");
            (200, json!({ "data": s }))
        }
        ("GET", p) if p == format!("/api/session/{ARCHIVED}") => {
            let mut s = info(ARCHIVED, "Old archived", 3);
            s["time"]["archived"] = json!(9);
            (200, json!({ "data": s }))
        }
        _ => (404, json!({ "_tag": "NotFound", "message": "no route" })),
    })
}

// ---- #62906: dialog buttons ---------------------------------------------------------------------------------------
fn buttons(a: &App) -> (Vec<String>, usize) {
    match a.dialogs.last().map(|d| &d.body) {
        Some(Body::Text(td)) => td
            .buttons
            .clone()
            .map(|b| (b.labels, b.active))
            .unwrap_or_default(),
        _ => Default::default(),
    }
}

fn hit(a: &App, want: &DialogHit) -> (u16, u16) {
    let (r, _) = a
        .dialog_hits
        .iter()
        .find(|(_, h)| h == want)
        .unwrap_or_else(|| panic!("{want:?} in {:?}", a.dialog_hits));
    (r.x, r.y)
}

fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}
