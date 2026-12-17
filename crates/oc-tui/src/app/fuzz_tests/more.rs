use super::*;

#[test]
fn fuzz_sse_events_and_render() {
    let seeds: u64 = std::env::var("OC_TUI_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let steps: usize = std::env::var("OC_TUI_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(80);
    let start: u64 = std::env::var("OC_TUI_FUZZ_START")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let mut failures = Vec::new();
    for seed in start..start + seeds {
        if let Err(e) = run_seed(seed, steps) {
            failures.push(e);
            if failures.len() >= 5 {
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Every width at a few heights and every height at a few widths (`OC_TUI_SWEEP_FULL=1`: every
/// size up to 130x45). Narrower than 10 columns, dialogs used to compute `width - 10` in u16.
#[test]
fn render_every_size() {
    let full = std::env::var("OC_TUI_SWEEP_FULL").is_ok();
    let mut sizes: Vec<(u16, u16)> = Vec::new();
    for w in 0..=130u16 {
        for h in 0..=45u16 {
            let edge_h = [0, 1, 2, 3, 4, 5, 7, 10, 14, 16, 24, 40].contains(&h);
            let edge_w = [0, 1, 2, 5, 9, 10, 43, 44, 64, 80, 120, 121].contains(&w);
            if full || edge_h || edge_w {
                sizes.push((w, h));
            }
        }
    }
    for (name, mut a) in sweep_states() {
        for &(w, h) in &sizes {
            let res =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(&mut a, w, h)));
            assert!(res.is_ok(), "{name}: panic rendering at {w}x{h}");
        }
    }
}

/// The embedded terminal (vt100 on the UI thread) on PTY output and resizes, as full-screen
/// programs produce them, rendered into small and normal panes.
#[test]
fn fuzz_terminal_emulator() {
    let theme = crate::theme::ThemeManager::new(None, crate::theme::Mode::Dark, None).current;
    let chunks: &[&[u8]] = &[
        b"hello",
        "漢字👨‍👩‍👧‍👦e\u{301}".as_bytes(),
        b"\x1b[31m",
        b"\x1b[2J",
        b"\x1b[H",
        b"\x1b[999;999H",
        b"\x1b[5;2r",
        b"\x1b[0;0r",
        b"\x1b[?1049h",
        b"\x1b[?1049l",
        b"\x1b[10L",
        b"\x1b[10M",
        b"\x1b[10@",
        b"\x1b[10P",
        b"\x1b[10X",
        b"\x1b[S",
        b"\x1b[T",
        b"\x1bD",
        b"\x1bM",
        b"\x1bE",
        b"\x1b7",
        b"\x1b8",
        b"\x1bc",
        b"\r\n",
        b"\t\t\t",
        b"\x08\x08",
        b"\x1b[?25l",
        b"\x1b[38;2;1;2;3m",
        b"\x1b[48;5;200m",
        b"\x1b[7m",
        b"\x1b[4h",
        b"\x1b[?7l",
        b"\x1b[?7h",
        b"\xff\xfe",
        b"\x1b[",
        "全角全角全角全角".as_bytes(),
        b"\x1b[1;1H\x1b[2K",
        b"\x1b[J",
        b"\x1b[1J",
        b"\x1b[K",
        b"\x1b[1K",
        b"\x1b[?6h",
        b"\x1b[?6l",
        b"\x1b[3g",
        b"\x1bH",
        b"\x1b[100G",
    ];
    for seed in 1..300u64 {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut st = super::terminal::TermState::new("pty_fuzz");
        st.set_size(
            *r.pick(&[0u16, 1, 2, 5, 24, 80]),
            *r.pick(&[0u16, 1, 2, 5, 80, 200]),
        );
        for _ in 0..60 {
            if r.chance(10) {
                st.set_size(
                    *r.pick(&[1u16, 2, 3, 24, 40, 80]),
                    *r.pick(&[1u16, 2, 3, 40, 80, 200]),
                );
            }
            st.process(r.pick(chunks));
            if r.chance(20) {
                let (w, h) = *r.pick(&[(1u16, 1u16), (3, 2), (40, 10), (100, 30)]);
                let mut buf =
                    ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, w, h));
                super::terminal::render_screen(
                    &mut buf,
                    ratatui::layout::Rect::new(1, 0, w.saturating_sub(1), h),
                    st.parser.screen(),
                    &theme,
                    true,
                    true,
                );
            }
        }
    }
}

/// Rich screens rendered at every terminal size up to 130x45 (a window resize hits every TUI in it
/// at once).
pub(super) fn sweep_states() -> Vec<(&'static str, App)> {
    let mut out = Vec::new();
    let ev = |kind: &str, data: Value| Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80_000,
        kind: kind.into(),
        data,
        ..Default::default()
    };
    // Busy session with a running shell, a streaming answer, tabs, sidebar and a toast.
    let mut a = app();
    a.config.set("tabs", Some(json!({"mode": "on"})));
    let sid = session(&mut a);
    a.store.remember(SessionInfo {
        id: "ses_other".into(),
        title: Some("全角のタイトル 👨‍👩‍👧‍👦 with a long tail".into()),
        location: LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        },
        ..Default::default()
    });
    a.tabs = vec![sid.clone(), "ses_other".into()];
    a.on_event(ev("session.execution.started", json!({"sessionID": sid})));
    a.on_event(ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9"}),
    ));
    a.on_event(ev("session.text.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "delta": "漢字 **bold** `code` |a|b|\n|-|-|\n|全角|x|\n\n```rust\nfn main() {}\n```\n> quote 👍"})));
    a.on_event(ev(
        "session.tool.input.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "id": "t9", "name": "bash"}),
    ));
    a.on_event(ev("session.tool.called", json!({"sessionID": sid, "assistantMessageID": "msg_9", "id": "t9", "input": {"command": "echo 漢字\tand tabs\nsecond line"}})));
    a.toast(Toast::new("error", "Something 全角 failed\nbadly").title("Failed"));
    a.views.entry(sid.clone()).or_default().sidebar_open = Some(true);
    out.push(("busy", a));
    // Vertical tabs and a permission prompt.
    let mut a = app();
    a.config
        .set("tabs", Some(json!({"mode": "on", "layout": "vertical"})));
    let sid = session(&mut a);
    a.tabs = vec![sid.clone()];
    a.store.permissions.insert(
        sid.clone(),
        vec![PermissionRequest {
            id: "per_1".into(),
            session_id: sid.clone(),
            action: "bash".into(),
            resources: vec!["rm -rf 漢字/build".into()],
            save: Some(vec!["rm *".into()]),
            metadata: Some(json!({"command": "rm -rf 漢字/build"})),
            ..Default::default()
        }],
    );
    out.push(("permission", a));
    // A form prompt.
    let mut a = app();
    let sid = session(&mut a);
    a.store.forms.insert(
        sid.clone(),
        vec![(
            FormInfo {
                id: "frm_1".into(),
                session_id: sid.clone(),
                title: "Setup 全角".into(),
                fields: vec![
                    json!({"key":"lang","type":"string","title":"Language","description":"Which language?","options":[{"value":"ts","label":"TypeScript"},{"value":"rs","label":"Rust 🦀"}],"custom":true}),
                    json!({"key":"tests","type":"boolean","title":"Tests"}),
                ],
                ..Default::default()
            },
            None,
        )],
    );
    out.push(("form", a));
    // Home with the command palette open.
    let mut a = app();
    a.run_command("command.palette.show", None);
    out.push(("palette", a));
    // Session list dialog.
    let mut a = app();
    session(&mut a);
    a.store.remember(SessionInfo {
        id: "ses_other".into(),
        title: Some("👨‍👩‍👧‍👦".repeat(30)),
        location: LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        },
        ..Default::default()
    });
    a.run_command("session.list", None);
    out.push(("sessions", a));
    out
}
