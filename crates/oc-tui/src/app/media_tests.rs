//! Stored media references in the transcript (#60116, `experimental.media_blob`; upstream's
//! `test/session-media-refs.test.tsx`): the transcript store reads with the `experimental-media-uri` capability, and
//! a rewind (undo, queued undo, revert) or fork reads a prompt's `media:` images back before it changes anything.

use super::tests::{app, session};
use super::*;
use crate::keymap::Stroke;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const HASH: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake";

#[test]
fn session_media_command_opens_navigable_pip_gallery() {
    let mut a = app();
    let sid = session(&mut a);
    let media: crate::api::types::Message = serde_json::from_value(json!({
        "id":"media-message", "type":"user", "files":[
            {"name":"still.png","mime":"image/png","uri":"data:image/png;base64,AA=="},
            {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="}
        ]
    }))
    .unwrap();
    a.store.messages.get_mut(&sid).unwrap().push(media);
    assert!(a.run_command("session.media.view", None));
    // Upstream opens the gallery at the newest item (`viewer_media` with no target).
    assert!(
        matches!(a.dialogs.last().map(|d| &d.body), Some(crate::ui::dialog::Body::Media(viewer)) if viewer.items.len() == 2 && viewer.index == 1)
    );
    a.on_key(Stroke::key("left"));
    assert!(
        matches!(a.dialogs.last().map(|d| &d.body), Some(crate::ui::dialog::Body::Media(viewer)) if viewer.index == 0)
    );
    a.on_key(Stroke::key("p"));
    assert!(a.dialogs.is_empty());
    assert!(
        a.pip_media
            .as_ref()
            .is_some_and(|viewer| viewer.pip && viewer.index == 0)
    );
}

#[test]
fn pip_commands_preserve_playback_expand_and_bound_placement() {
    let mut a = app();
    let sid = session(&mut a);
    let media: crate::api::types::Message = serde_json::from_value(json!({
        "id":"video-message", "type":"user", "files":[
            {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="}
        ]
    }))
    .unwrap();
    a.store.messages.get_mut(&sid).unwrap().push(media);
    assert!(a.run_command("session.media.view", None));
    if let Some(crate::ui::dialog::Body::Media(viewer)) = a.dialogs.last_mut().map(|d| &mut d.body)
    {
        viewer.playing = true;
        viewer.position_ms = 4_250;
        viewer.looping = true;
        viewer.toggle_pip();
    } else {
        panic!("media viewer should be open");
    }
    a.close_dialog();
    assert!(
        a.pip_media
            .as_ref()
            .is_some_and(|viewer| viewer.playing && viewer.position_ms == 4_250)
    );
    assert!(a.run_command("media.pip.move.right", None));
    assert_eq!(a.pip_media.as_ref().unwrap().pip_x, 2);
    assert!(a.run_command("media.pip.toggle", None));
    assert!(!a.pip_media.as_ref().unwrap().playing);
    assert!(a.run_command("media.pip.expand", None));
    assert!(a.pip_media.is_none());
    assert!(
        matches!(a.dialogs.last().map(|d| &d.body), Some(crate::ui::dialog::Body::Media(viewer)) if viewer.position_ms == 4_250 && viewer.looping && !viewer.playing)
    );
    // Muted/volume ride along too (upstream settings round-trip).
    a.close_dialog();
    assert!(a.run_command("session.media.view", None));
    if let Some(crate::ui::dialog::Body::Media(viewer)) = a.dialogs.last_mut().map(|d| &mut d.body)
    {
        viewer.muted = true;
        viewer.volume = 40;
        viewer.toggle_pip();
    }
    a.close_dialog();
    assert!(a.run_command("media.pip.expand", None));
    assert!(
        matches!(a.dialogs.last().map(|d| &d.body), Some(crate::ui::dialog::Body::Media(viewer)) if viewer.muted && viewer.volume == 40),
        "muted/volume preserved through PiP expand"
    );
}

#[test]
fn pip_can_be_dragged_with_terminal_mouse_events() {
    let mut a = app();
    a.pip_media = Some(crate::app::media::MediaViewer::new(
        vec![crate::app::media::MediaItem {
            id: "drag-video".into(),
            kind: crate::app::media::MediaKind::Video,
            mime: "video/mp4".into(),
            uri: "data:video/mp4;base64,AA==".into(),
            name: Some("clip.mp4".into()),
            directory: None,
        }],
        0,
    ));
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 14, 12));
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 19, 14));
    assert_eq!(
        (
            a.pip_media.as_ref().unwrap().pip_x,
            a.pip_media.as_ref().unwrap().pip_y
        ),
        (5, 2)
    );
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 19, 14));
    assert!(a.pip_drag_origin.is_none());
}

#[tokio::test]
async fn missing_ffplay_shows_a_visible_audio_warning() {
    let mut a = app();
    a.media_audio = crate::app::media::MediaAudio::with_binary(
        std::env::temp_dir()
            .join("definitely-missing-ffplay")
            .into_os_string(),
    );
    let mut viewer = crate::app::media::MediaViewer::new(
        vec![crate::app::media::MediaItem {
            id: "audio-failure".into(),
            kind: crate::app::media::MediaKind::Video,
            mime: "video/mp4".into(),
            uri: "data:video/mp4;base64,AA==".into(),
            name: Some("clip.mp4".into()),
            directory: None,
        }],
        0,
    );
    viewer.playing = true;
    a.pip_media = Some(viewer);
    a.reconcile_media_audio();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    a.reconcile_media_audio();
    assert!(
        a.toast
            .as_ref()
            .is_some_and(|toast| toast.message.contains("Audio playback unavailable"))
    );
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_transcript_reads_with_media_refs_and_undo_loads_a_refs_bytes_before_rewinding() {
    let (mut a, mut rx, log) = flow(routes(image)).await;
    let sid = with_shot(&mut a, 1);
    a.fetch_messages(&sid);
    a.fetch_pending(&sid);
    drive_until(&mut a, &mut rx, 3000, |_| log.calls().len() >= 2).await;
    assert_eq!(
        log.capability("GET /api/session/ses_test/message "),
        Some(Some("experimental-media-uri".into()))
    );
    assert_eq!(
        log.capability("GET /api/session/ses_test/inbox "),
        Some(Some("experimental-media-uri".into()))
    );
    // Mini mode and other readers keep inline bytes.
    a.client.messages(&sid, 10, None).await.unwrap();
    assert_eq!(log.0.lock().unwrap().last().unwrap().1, None);
    log.0.lock().unwrap().clear();
    a.store.messages.insert(
        sid.clone(),
        vec![Message::from_value(shot("msg_shot", 1)).unwrap()],
    );

    a.run_command("session.undo", None);
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.editor.text.contains("What is in")
    })
    .await;
    let calls = log.calls();
    assert_eq!(
        calls.first().map(String::as_str),
        Some(format!("GET /api/experimental/media/{HASH} 200").as_str())
    );
    assert_eq!(
        calls.last().map(String::as_str),
        Some("POST /api/session/ses_test/revert/stage 200")
    );
    assert_eq!(
        a.editor
            .info()
            .files
            .iter()
            .map(|f| f["uri"].as_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        [png_uri()]
    );
    // A hash names its bytes: the next restore reads nothing.
    assert!(a.media.peek(&format!("media:{HASH}")).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undo_goes_ahead_without_an_image_the_server_no_longer_has() {
    let (mut a, mut rx, log) = flow(routes(gone)).await;
    with_shot(&mut a, 1);
    a.run_command("session.undo", None);
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.editor.text.contains("What is in")
    })
    .await;
    let toast = a.toast.clone().unwrap();
    assert_eq!(
        (toast.variant.as_str(), toast.message.as_str()),
        (
            "warning",
            "An image in this message is no longer stored, so it can't be restored"
        )
    );
    assert!(a.editor.info().files.is_empty());
    assert_eq!(
        log.calls().last().map(String::as_str),
        Some("POST /api/session/ses_test/revert/stage 200")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn several_missing_images_are_counted() {
    let (mut a, mut rx, _) = flow(routes(gone)).await;
    with_shot(&mut a, 2);
    a.run_command("session.undo", None);
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.editor.text.contains("What is in")
    })
    .await;
    assert_eq!(
        a.toast.clone().unwrap().message,
        "2 images in this message are no longer stored, so they can't be restored"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undo_keeps_the_message_when_an_image_read_fails_for_another_reason() {
    let (mut a, mut rx, log) = flow(routes(unavailable)).await;
    with_shot(&mut a, 1);
    a.run_command("session.undo", None);
    drive_until(&mut a, &mut rx, 3000, |a| a.toast.is_some()).await;
    settle(&mut a, &mut rx).await;
    assert_eq!(
        log.calls(),
        [format!("GET /api/experimental/media/{HASH} 503")]
    );
    let toast = a.toast.clone().unwrap();
    assert_eq!(
        (
            toast.variant.as_str(),
            toast.message.as_str(),
            toast.duration
        ),
        ("error", "unavailable", 5000)
    );
    assert_eq!(a.editor.text, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_undo_reads_media_before_cancelling() {
    for (media, files) in [(image as fn() -> Reply, 1), (gone, 0)] {
        let (mut a, mut rx, log) = flow(routes(media)).await;
        let sid = session(&mut a);
        let mut payload = shot("msg_queued", 1);
        payload
            .as_object_mut()
            .unwrap()
            .retain(|k, _| matches!(k.as_str(), "text" | "files"));
        a.store.admit_local(InboxItem {
            id: "msg_queued".into(),
            session_id: sid,
            kind: "user".into(),
            payload,
            delivery: "queue".into(),
            time: MessageTime {
                created: 4,
                ..Default::default()
            },
        });
        a.undo_queued("msg_queued");
        drive_until(&mut a, &mut rx, 3000, |a| {
            a.editor.text.contains("What is in")
        })
        .await;
        let status = if files == 1 { 200 } else { 404 };
        assert_eq!(
            log.calls(),
            [
                format!("GET /api/experimental/media/{HASH} {status}"),
                "DELETE /api/session/ses_test/inbox/msg_queued 204".into()
            ]
        );
        assert_eq!(a.editor.info().files.len(), files);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_undo_whose_read_fails_cancels_nothing() {
    let (mut a, mut rx, log) = flow(routes(unavailable)).await;
    let sid = session(&mut a);
    let mut payload = shot("msg_queued", 1);
    payload
        .as_object_mut()
        .unwrap()
        .retain(|k, _| matches!(k.as_str(), "text" | "files"));
    a.store.admit_local(InboxItem {
        id: "msg_queued".into(),
        session_id: sid,
        kind: "user".into(),
        payload,
        delivery: "queue".into(),
        time: MessageTime {
            created: 4,
            ..Default::default()
        },
    });
    a.undo_queued("msg_queued");
    drive_until(&mut a, &mut rx, 3000, |a| a.toast.is_some()).await;
    settle(&mut a, &mut rx).await;
    assert_eq!(
        log.calls(),
        [format!("GET /api/experimental/media/{HASH} 503")]
    );
    let toast = a.toast.clone().unwrap();
    assert_eq!(
        (toast.title.as_deref(), toast.message.as_str()),
        (Some("Failed to undo pending prompt"), "unavailable")
    );
    assert!(a.pending_actions.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_reads_media_first() {
    // Gone: the revert goes ahead with a warning.
    let (mut a, mut rx, log) = flow(routes(gone)).await;
    let sid = with_shot(&mut a, 1);
    a.revert_message(&sid, "msg_shot");
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.editor.text.contains("What is in")
    })
    .await;
    assert_eq!(
        log.calls(),
        [
            format!("GET /api/experimental/media/{HASH} 404"),
            "POST /api/session/ses_test/revert/stage 200".into()
        ]
    );
    assert!(
        a.toast
            .clone()
            .unwrap()
            .message
            .contains("no longer stored")
    );
    // Unavailable: nothing is reverted.
    let (mut a, mut rx, log) = flow(routes(unavailable)).await;
    let sid = with_shot(&mut a, 1);
    a.revert_message(&sid, "msg_shot");
    drive_until(&mut a, &mut rx, 3000, |a| a.toast.is_some()).await;
    settle(&mut a, &mut rx).await;
    assert_eq!(
        log.calls(),
        [format!("GET /api/experimental/media/{HASH} 503")]
    );
    assert_eq!(a.editor.text, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forking_from_a_prompt_whose_image_is_gone_does_not_fork() {
    let (mut a, mut rx, log) = flow(routes(gone)).await;
    let sid = with_shot(&mut a, 1);
    a.fork(&sid, Some("msg_shot".into()));
    drive_until(&mut a, &mut rx, 3000, |a| a.toast.is_some()).await;
    settle(&mut a, &mut rx).await;
    assert_eq!(
        log.calls(),
        [format!("GET /api/experimental/media/{HASH} 404")]
    );
    let toast = a.toast.clone().unwrap();
    assert_eq!(
        (
            toast.variant.as_str(),
            toast.message.as_str(),
            toast.duration
        ),
        ("error", "gone", 5000)
    );
    assert!(a.dialogs.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_opens_with_the_prompt_read_back() {
    let (mut a, mut rx, log) = flow(routes(image)).await;
    let sid = with_shot(&mut a, 1);
    a.fork(&sid, Some("msg_shot".into()));
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.session_id() == Some("ses_forked")
    })
    .await;
    assert_eq!(
        log.calls()[..2],
        [
            format!("GET /api/experimental/media/{HASH} 200"),
            "POST /api/session/ses_test/fork 200".into()
        ]
    );
    assert_eq!(a.editor.text, "What is in [Image 1]");
    assert_eq!(
        a.editor
            .info()
            .files
            .iter()
            .map(|f| f["uri"].as_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        [png_uri()]
    );
}

/// Upstream cli-rs `the_pip_stays_on_screen_wherever_it_is_dragged`, ported: same invariants
/// over randomized screens/aspects/drags (deterministic LCG in place of their seeded Rng).
#[test]
fn pip_size_and_place_stay_on_screen() {
    let mut state: u64 = 19;
    let mut below = |n: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % n.max(1)
    };
    let aspects = [16.0 / 9.0, 4.0 / 3.0, 1.0, 9.0 / 16.0, 21.0 / 9.0];
    for _ in 0..20_000 {
        let screen = (1 + below(240) as u16, 1 + below(90) as u16);
        let aspect = aspects[below(aspects.len() as u64) as usize];
        let cell_aspect = [2.0, 2.2, 1.8][below(3) as usize];
        let (width, rows) = crate::app::media::pip_size(screen, aspect, cell_aspect);
        assert!(
            width <= screen.0.max(1) && width >= screen.0.min(24) && width <= 48,
            "{width} in {screen:?}"
        );
        assert!(
            rows >= 2 && rows <= (screen.1 / 2).max(2),
            "{rows} in {screen:?}"
        );
        let moved = (below(3) > 0).then(|| (below(600) as i32 - 300, below(200) as i32 - 100));
        let (left, top) = crate::app::media::pip_place(screen, (width, rows), moved);
        if width <= screen.0 {
            assert!(left + width <= screen.0, "{left}+{width} past {screen:?}");
        }
        if rows + 2 <= screen.1 {
            assert!(top + rows + 2 <= screen.1, "{top}+{rows} past {screen:?}");
        }
        if let Some((x, y)) = moved {
            let inside = |value: i32, low: i32, high: i32| low <= value && value <= high;
            if inside(x, 0, i32::from(screen.0) - i32::from(width)) {
                assert_eq!(
                    i32::from(left),
                    x,
                    "a drag inside the screen moves it there"
                );
            }
            if inside(y, 0, i32::from(screen.1) - i32::from(rows) - 2) {
                assert_eq!(i32::from(top), y, "a drag inside the screen moves it there");
            }
        }
    }
}

/// Upstream `a_press_on_a_pip_control_drags_nothing` (port form): the bottom chrome rows
/// carrying the PiP controls do not start a drag.
#[test]
fn pip_control_row_press_does_not_drag() {
    let mut a = app();
    a.pip_media = Some(crate::app::media::MediaViewer::new(
        vec![crate::app::media::MediaItem {
            id: "drag-video".into(),
            kind: crate::app::media::MediaKind::Video,
            mime: "video/mp4".into(),
            uri: "data:video/mp4;base64,AA==".into(),
            name: Some("clip.mp4".into()),
            directory: None,
        }],
        0,
    ));
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    // Bottom chrome row (row 17 of rect 10..18): press starts no drag.
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 14, 17));
    assert!(
        a.pip_drag_origin.is_none(),
        "control-row press must not drag"
    );
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 20, 20));
    assert_eq!(a.pip_media.as_ref().unwrap().pip_x, 0);
    // Body press still drags.
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 14, 12));
    assert!(a.pip_drag_origin.is_some());
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 14, 12));
    assert!(a.pip_drag_origin.is_none());
}

/// Upstream `a_reply_shows_the_videos_it_names_and_the_viewer_lists_them` (port form):
/// a finished reply naming an existing local video resolves through the existence check,
/// the missing name does not, and the gallery lists the found file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reply_named_video_resolves_to_gallery() {
    let (mut a, mut rx, _log) = flow(routes(gone)).await;
    a.opts.local_server = true;
    a.config.set("session.image_preview", Some(json!(true)));
    let work = std::env::temp_dir().join(format!("oc-tui-reply-{}", crate::util::id_body(false)));
    std::fs::create_dir_all(work.join("out")).unwrap();
    std::fs::write(work.join("out/clip.mp4"), b"fake-video").unwrap();
    let sid = "ses_reply_media".to_string();
    a.store.remember(crate::api::types::SessionInfo {
        id: sid.clone(),
        agent: Some("build".into()),
        location: crate::api::types::LocationRef {
            directory: work.display().to_string(),
            workspace_id: None,
        },
        ..Default::default()
    });
    let reply = Message::from_value(json!({
        "id": "msg_reply", "type": "assistant", "agent": "build",
        "time": {"created": 2000, "completed": 3000}, "finish": "stop",
        "content": [{"type": "text", "id": "t", "text": "Rendered `out/clip.mp4` and out/missing.mp4."}]
    }))
    .unwrap();
    a.store.messages.insert(sid.clone(), vec![reply]);

    a.ensure_reply_checks(&sid);
    let clip = work.join("out/clip.mp4").display().to_string();
    let missing = work.join("out/missing.mp4").display().to_string();
    drive_until(&mut a, &mut rx, 5000, |app| {
        app.reply_checks.contains_key(&clip)
    })
    .await;
    assert!(a.reply_found(&clip), "existing named video found");
    drive_until(&mut a, &mut rx, 3000, |app| {
        app.reply_checks.contains_key(&missing)
    })
    .await;
    assert!(
        !a.reply_found(&missing),
        "missing named video stays unfound"
    );
    // Next frame's sync refreshes the cached reply items from the completed checks.
    a.ensure_reply_checks(&sid);

    let home = a.reply_home();
    let items = crate::app::media::collect_media_with_reply(
        a.store.messages(&sid),
        Some(work.to_str().unwrap()),
        home.as_deref(),
        &|file| a.reply_found(file),
        true,
    );
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].id, "msg_reply:text:0:0");
    assert_eq!(items[0].name.as_deref(), Some("clip.mp4"));

    // The rendered transcript carries an inline strip for the found file.
    let (lines, _marks) = a.render_transcript_lines(&sid, 100);
    assert!(
        lines.iter().any(|l| l.image.as_ref().is_some_and(|img| img
            .strip
            .uris
            .iter()
            .any(|u| u.contains("clip.mp4")))),
        "reply strip renders for the found file"
    );

    // The transcript environment carries the found reply item for inline tiles.
    let env = a.transcript_env(&sid);
    assert_eq!(env.reply_media.len(), 1);
    assert_eq!(env.reply_media[0].uri, items[0].uri);
}

/// Seek-bar scrub (upstream `SeekBar::mouse`): press pauses and seeks throttled, drag
/// scrubs, release lands the seek and resumes playback.
#[test]
fn seek_bar_scrub_lands_and_resumes() {
    let mut a = app();
    let sid = session(&mut a);
    let media: crate::api::types::Message = serde_json::from_value(json!({
        "id":"video-message", "type":"user", "files":[
            {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="}
        ]
    }))
    .unwrap();
    a.store.messages.get_mut(&sid).unwrap().push(media);
    assert!(a.run_command("session.media.view", None));
    {
        let Some(crate::ui::dialog::Body::Media(viewer)) =
            a.dialogs.last_mut().map(|d| &mut d.body)
        else {
            panic!("media viewer should be open");
        };
        viewer.duration_ms = Some(60_000);
        viewer.position_ms = 30_000;
        viewer.playing = true;
    }
    // The seek row renders with filled/head/track runs.
    let frame = super::tests::render(&mut a, 100, 30);
    assert!(
        frame
            .iter()
            .any(|l| l.contains('━') && l.contains('●') && l.contains('─')),
        "seek bar row renders: {frame:?}"
    );
    a.seek_bar_rect = Some(ratatui::layout::Rect::new(20, 15, 40, 1));
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let position = |a: &App| match a.dialogs.last().map(|d| &d.body) {
        Some(crate::ui::dialog::Body::Media(v)) => (v.position_ms, v.playing, v.seek_scrubbing),
        _ => panic!("viewer closed"),
    };
    // Press at column 20 (bar start): pauses and seeks to 0.
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 20, 15));
    assert_eq!(position(&a), (0, false, true));
    // Drag to column 40 (middle): throttled pending seek (45000 would exceed spacing
    // only if applied sooner than 120 ms; position stays until land on release).
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 40, 15));
    // Release at column 50: lands at 30/39 of 60s and resumes playback.
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 50, 15));
    let (pos, playing, scrubbing) = position(&a);
    assert_eq!(pos, 46_154, "release lands at the pointer column");
    assert!(playing, "playback resumes after scrub");
    assert!(!scrubbing);
}

/// Upstream `a_press_on_a_pip_control_drags_nothing` + click actions: pressing the
/// expand/close glyphs never drags; releasing over the same glyph fires it.
#[test]
fn pip_control_press_never_drags_and_click_fires() {
    let viewer = || {
        crate::app::media::MediaViewer::new(
            vec![crate::app::media::MediaItem {
                id: "click-video".into(),
                kind: crate::app::media::MediaKind::Video,
                mime: "video/mp4".into(),
                uri: "data:video/mp4;base64,AA==".into(),
                name: Some("clip.mp4".into()),
                directory: None,
            }],
            0,
        )
    };
    let event = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    // Expand control at (26,10) within pip rect (10,10,20,8): press + drag moves nothing;
    // release over it expands into the viewer.
    let mut a = app();
    a.pip_media = Some(viewer());
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    a.pip_expand_rect = Some(ratatui::layout::Rect::new(26, 10, 1, 1));
    a.pip_close_rect = Some(ratatui::layout::Rect::new(28, 10, 1, 1));
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 26, 10));
    assert!(a.pip_drag_origin.is_none(), "control press starts no drag");
    a.on_mouse(event(MouseEventKind::Drag(MouseButton::Left), 10, 4));
    assert_eq!(
        (
            a.pip_media.as_ref().unwrap().pip_x,
            a.pip_media.as_ref().unwrap().pip_y
        ),
        (0, 0),
        "dragging from a control moves nothing"
    );
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 26, 10));
    assert!(a.pip_media.is_none(), "expand click closes the PiP");
    assert!(
        matches!(
            a.dialogs.last().map(|d| &d.body),
            Some(crate::ui::dialog::Body::Media(_))
        ),
        "expand opens the viewer"
    );

    // Close control: release over it closes the PiP with no viewer.
    let mut a = app();
    a.pip_media = Some(viewer());
    a.pip_rect = Some(ratatui::layout::Rect::new(10, 10, 20, 8));
    a.pip_expand_rect = Some(ratatui::layout::Rect::new(26, 10, 1, 1));
    a.pip_close_rect = Some(ratatui::layout::Rect::new(28, 10, 1, 1));
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 28, 10));
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 12, 12));
    assert!(
        a.pip_media.is_some(),
        "release off the control cancels the click"
    );
    a.on_mouse(event(MouseEventKind::Down(MouseButton::Left), 28, 10));
    a.on_mouse(event(MouseEventKind::Up(MouseButton::Left), 28, 10));
    assert!(a.pip_media.is_none(), "close click closes the PiP");
    assert!(a.dialogs.is_empty(), "close opens no viewer");
}
