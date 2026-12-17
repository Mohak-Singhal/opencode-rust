//! The 2.3.0 catch-up of the terminal UI: transcript verbosity low by default (#63207), the footer's live work
//! count and the composer tabs as click targets (#60168), the prompt history keeping the live draft (#63262),
//! undo bringing back a paste (#63265), copying a prompt selection by position (#63275) and session links
//! (#63224, #63247) in assistant text, compaction summaries and the `/btw` answer.
use super::tests::{app, render, session};
use super::*;
use crate::keymap::Stroke;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};
use std::sync::Arc;

use super::catchup227_tests::{Handler, drive_until, flow};

mod more;
fn joined(lines: &[String]) -> String {
    lines.join("\n")
}

fn mouse(a: &mut App, kind: MouseEventKind, x: u16, y: u16, modifiers: KeyModifiers) {
    a.on_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers,
    });
}

/// A plain click at (x, y).
fn click(a: &mut App, x: u16, y: u16) {
    mouse(
        a,
        MouseEventKind::Down(MouseButton::Left),
        x,
        y,
        KeyModifiers::NONE,
    );
    mouse(
        a,
        MouseEventKind::Up(MouseButton::Left),
        x,
        y,
        KeyModifiers::NONE,
    );
}

/// Screen cell of the first occurrence of `needle` (column in cells, not bytes).
fn find(lines: &[String], needle: &str) -> Option<(u16, u16)> {
    lines.iter().enumerate().find_map(|(y, l)| {
        l.find(needle)
            .map(|b| (crate::util::locale::width(&l[..b]) as u16, y as u16))
    })
}

fn at(lines: &[String], needle: &str) -> (u16, u16) {
    find(lines, needle).unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", joined(lines)))
}

// ---- #60168: the footer's `N subagents · M shells` and the composer tabs are clickable ----------------------------
const CHILD: &str = "ses_child";

fn live_work(a: &mut App, subagent: bool) {
    let sid = a.session_id().unwrap().to_string();
    a.store.remember(SessionInfo {
        id: CHILD.into(),
        parent_id: Some(sid.clone()),
        title: Some("First".into()),
        ..Default::default()
    });
    a.store.active.insert(CHILD.into(), subagent);
    a.store.location_mut("/work/proj").shells = vec![crate::api::types::ShellInfo {
        id: "sh_1".into(),
        status: "running".into(),
        command: "bun test".into(),
        metadata: Some(json!({ "sessionID": sid })),
    }];
}

// ---- #63262: prompt history keeps the live draft ---------------------------------------------------------------
fn with_history(entries: &[&str]) -> App {
    let mut a = app();
    for t in entries {
        a.history.append(crate::state::PromptInfo {
            text: (*t).into(),
            mode: Some("normal".into()),
            ..Default::default()
        });
    }
    a
}

fn typed(a: &mut App, text: &str) {
    for c in text.chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
}

// ---- #63224, #63247: session links ----------------------------------------------------------------------------
fn sid(name: &str) -> String {
    format!(
        "ses_{}",
        name.repeat(26).chars().take(26).collect::<String>()
    )
}

fn info(id: &str, title: &str) -> Value {
    json!({ "id": id, "projectID": "prj_1", "title": title, "location": { "directory": "/work/proj" }, "time": { "created": 1, "updated": 1 } })
}

fn remember(a: &mut App, id: &str, title: &str, archived: bool) {
    let mut s: SessionInfo = serde_json::from_value(info(id, title)).unwrap();
    if archived {
        s.time.archived = Some(2);
    }
    a.store.remember(s);
}

fn assistant(id: &str, text: &str) -> Value {
    json!({"id": id, "type": "assistant", "agent": "build", "model": {"id": "claude-sonnet", "providerID": "anthropic"},
           "time": {"created": 2000, "completed": 3000}, "finish": "stop", "content": [{"type": "text", "text": text}]})
}

/// The current session `current` showing `messages`.
fn transcript(a: &mut App, current: &str, messages: Vec<Value>) {
    remember(a, current, "Current", false);
    let mut all = vec![
        json!({"id": "msg_0001", "type": "user", "text": "Which sessions?", "time": {"created": 1000}}),
    ];
    all.extend(messages);
    a.store.messages.insert(
        current.into(),
        serde_json::from_value(Value::Array(all)).unwrap(),
    );
    a.store.loaded.insert(format!("session:{current}"));
    a.store.loaded.insert(format!("session.message:{current}"));
    a.store.loaded.insert(format!("session.pending:{current}"));
    a.route = Route::Session(current.into());
}

/// Texts of the linked runs on screen, with their targets.
fn links(a: &App, sid: &str, width: usize) -> Vec<(String, String)> {
    let (lines, _) = a.render_transcript_lines(sid, width);
    lines
        .iter()
        .flat_map(|l| l.segs.iter())
        .filter_map(|s| match s.link.as_deref() {
            Some(crate::ui::text::Click::SessionLink(id)) => {
                Some((s.text.trim().to_string(), id.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The cache matches the reference render.
fn same_as_reference(a: &mut App, sid: &str, width: usize) {
    a.transcript_sync(sid, width);
    let (lines, _) = a.render_transcript_lines(sid, width);
    assert_eq!(a.tcache.to_vec(), lines);
}

fn session_routes(unknown: String) -> Handler {
    Arc::new(
        move |method: &str, path: &str| match (method, path.strip_prefix("/api/session/")) {
            ("GET", Some(id)) if id == unknown => {
                (200, json!({ "data": info(&unknown, "Looked up") }))
            }
            ("GET", Some(id)) => (
                404,
                json!({ "_tag": "SessionNotFoundError", "sessionID": id, "message": format!("Session not found: {id}") }),
            ),
            _ => (404, json!({ "_tag": "NotFound", "message": "no route" })),
        },
    )
}
