//! Stored media references in the transcript (#60116, `experimental.media_blob`; upstream's
//! `test/session-media-refs.test.tsx`): the transcript store reads with the `experimental-media-uri` capability, and
//! a rewind (undo, queued undo, revert) or fork reads a prompt's `media:` images back before it changes anything.
use super::*;
use crate::keymap::Stroke;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::tests::{app, session};

mod more;
mod more2;
const HASH: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake";

/// What the mock answers: status, content type, body.
type Reply = (u16, &'static str, Vec<u8>);
type Handler = Arc<dyn Fn(&str, &str) -> Reply + Send + Sync>;

/// Requests as `METHOD path status`, and the capability header of each.
type LogEntries = Vec<(String, Option<String>)>;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<LogEntries>>);

impl Log {
    fn calls(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(c, _)| c.clone())
            .collect()
    }
    fn capability(&self, prefix: &str) -> Option<Option<String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|(c, _)| c.starts_with(prefix))
            .map(|(_, h)| h.clone())
    }
}

async fn serve(route: Handler, log: Log) -> String {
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
                        break head;
                    }
                };
                let line = head.lines().next().unwrap_or("").to_string();
                let mut it = line.split(' ');
                let method = it.next().unwrap_or("").to_string();
                let path = it
                    .next()
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let capability = head.lines().find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("x-opencode-capabilities"))
                        .map(|(_, v)| v.trim().to_string())
                });
                let (status, ctype, body) = route(&method, &path);
                log.0
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path} {status}"), capability));
                let mut resp =
                    format!("HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()).into_bytes();
                resp.extend_from_slice(&body);
                let _ = sock.write_all(&resp).await;
            });
        }
    });
    url
}

async fn flow(route: Handler) -> (App, tokio::sync::mpsc::UnboundedReceiver<AppMsg>, Log) {
    let log = Log::default();
    let url = serve(route, log.clone()).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    (a, rx, log)
}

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

/// Lets anything that should not follow (a rewind after a failed read) show up.
async fn settle(a: &mut App, rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppMsg>) {
    drive_until(a, rx, 300, |_| false).await;
}

fn json_reply(status: u16, v: Value) -> Reply {
    (status, "application/json", v.to_string().into_bytes())
}

/// `media`: how `GET /api/experimental/media/<hash>` answers.
fn routes(media: fn() -> Reply) -> Handler {
    Arc::new(move |method: &str, path: &str| match (method, path) {
        ("GET", p) if p.starts_with("/api/experimental/media/") => media(),
        ("POST", p) if p.ends_with("/interrupt") => json_reply(200, json!({ "data": true })),
        ("POST", p) if p.ends_with("/revert/stage") => {
            json_reply(200, json!({ "data": { "messageID": "msg_shot" } }))
        }
        ("POST", p) if p.ends_with("/fork") => json_reply(
            200,
            json!({ "data": { "id": "ses_forked", "title": "Forked" } }),
        ),
        ("DELETE", _) => (204, "application/json", vec![]),
        ("GET", p) if p.ends_with("/message") => {
            json_reply(200, json!({ "data": [], "cursor": {} }))
        }
        _ => json_reply(200, json!({ "data": null })),
    })
}

fn image() -> Reply {
    (200, "image/png", PNG.to_vec())
}

/// What the server answers once a blob is swept.
fn gone() -> Reply {
    json_reply(
        404,
        json!({ "_tag": "FileNotFoundError", "path": format!("/api/experimental/media/{HASH}"), "message": "gone" }),
    )
}

/// A failure where the blob may still exist.
fn unavailable() -> Reply {
    (503, "text/plain", b"unavailable".to_vec())
}

fn shot(id: &str, images: usize) -> Value {
    let file = |i: usize| {
        json!({ "uri": format!("media:{HASH}"), "mime": "image/png", "source": { "type": "inline" }, "name": "shot.png",
                "mention": { "start": 11 + i * 10, "end": 20 + i * 10, "text": format!("[Image {}]", i + 1) } })
    };
    json!({ "id": id, "type": "user", "text": "What is in [Image 1]", "time": { "created": 1 }, "files": (0..images).map(file).collect::<Vec<_>>() })
}

/// The session with `msg_shot` (a prompt with `images` media refs) as its last user message.
fn with_shot(a: &mut App, images: usize) -> String {
    let sid = session(a);
    a.store.messages.insert(
        sid.clone(),
        vec![Message::from_value(shot("msg_shot", images)).unwrap()],
    );
    sid
}

fn png_uri() -> String {
    use base64::Engine as _;
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(PNG)
    )
}
