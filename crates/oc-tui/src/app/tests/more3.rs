use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migration_poll_until_completed() {
    let (url, hits) = migration_server(vec![
        r#"{"status":"running","progress":{"label":"Clearing old events"}}"#,
        r#"{"status":"running","progress":{"label":"Migrating sessions","numerator":1,"denominator":2}}"#,
        r#"{"status":"completed"}"#,
    ])
    .await;
    let (tx, mut rx) = unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    let started = std::time::Instant::now();
    a.start_migration_poll();
    let seen = drive(&mut a, &mut rx, 5).await;
    assert_eq!(
        seen,
        vec![
            Some("Clearing old events".into()),
            Some("Migrating sessions 1/2".into()),
            None
        ]
    );
    // First poll after 1 s, then every second; nothing after `completed`.
    assert!(started.elapsed() >= std::time::Duration::from_millis(3000));
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(a.toast.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migration_poll_stops_on_error() {
    let (url, hits) = migration_server(vec![
        r#"{"status":"required"}"#,
        r#"{"status":"error","error":"disk full\nCaused by: boom"}"#,
    ])
    .await;
    let (tx, mut rx) = unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    a.start_migration_poll();
    let seen = drive(&mut a, &mut rx, 4).await;
    assert_eq!(seen, vec![None, None]);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    let toast = a.toast.clone().unwrap();
    assert_eq!(
        (toast.title.as_deref(), toast.message.as_str()),
        (Some("Data migration failed"), "disk full\nCaused by: boom")
    );
}

#[test]
fn busy_status_line_wide_and_narrow() {
    let mut a = app();
    let sid = busy_fixture(&mut a);
    // Request out, no tokens yet: animations are off in the fixture, so the glyph is static.
    let lines = render(&mut a, 100, 40);
    assert_eq!(
        busy_row(&lines).trim(),
        "⋯ Waiting for Claude Sonnet 4.5… (12s · esc to interrupt)",
        "{}",
        lines.join("\n")
    );
    // The line sits one blank row above the prompt box; upstream's footer bar stays.
    let row = lines
        .iter()
        .position(|l| l.contains("Waiting for"))
        .unwrap();
    assert!(lines[row + 1].trim().is_empty(), "{}", lines.join("\n"));
    assert!(
        lines[row + 2].trim_start().starts_with('┃'),
        "{}",
        lines.join("\n")
    );
    assert!(
        contains(&lines, "[⋯] esc interrupt"),
        "{}",
        lines.join("\n")
    );
    let lines = render(&mut a, 40, 30);
    assert_eq!(
        busy_row(&lines).trim(),
        "⋯ Waiting for Claude Sonnet 4.5… (12s)",
        "{}",
        lines.join("\n")
    );
    // A running tool.
    a.on_event(busy_ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(busy_ev(
        "session.tool.input.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "id": "t9", "name": "bash"}),
    ));
    a.on_event(busy_ev("session.tool.called", json!({"sessionID": sid, "assistantMessageID": "msg_9", "id": "t9", "input": {"command": "npm test"}})));
    // The command goes on its own row under the status, then a blank row, then the prompt box.
    let lines = render(&mut a, 100, 40);
    assert_eq!(
        busy_row(&lines).trim(),
        "⋯ Running shell… (12s · ↓ ~6 tokens · esc to interrupt)",
        "{}",
        lines.join("\n")
    );
    let row = lines
        .iter()
        .position(|l| l.contains("Running shell…"))
        .unwrap();
    assert_eq!(lines[row + 1].trim(), "$ npm test", "{}", lines.join("\n"));
    assert!(lines[row + 2].trim().is_empty(), "{}", lines.join("\n"));
    assert!(
        lines[row + 3].trim_start().starts_with('┃'),
        "{}",
        lines.join("\n")
    );
    let lines = render(&mut a, 40, 30);
    assert_eq!(
        busy_row(&lines).trim(),
        "⋯ Running shell… (12s · ↓ ~6 tokens)",
        "{}",
        lines.join("\n")
    );
    // Armed interrupt.
    a.on_key(Stroke::key("escape"));
    let lines = render(&mut a, 100, 40);
    assert!(
        busy_row(&lines).ends_with("esc again to interrupt)"),
        "{}",
        lines.join("\n")
    );
    // Idle: gone.
    a.on_event(busy_ev(
        "session.execution.succeeded",
        json!({"sessionID": sid}),
    ));
    let lines = render(&mut a, 100, 40);
    assert!(
        !lines.iter().any(|l| l.contains("Running shell…")
            || l.contains("$ npm test")
            || l.contains("to interrupt")),
        "{}",
        lines.join("\n")
    );
    assert!(a.busy.is_empty());
}

#[test]
fn busy_status_replaces_the_live_thinking_row() {
    let mut a = app();
    // These rows show at medium verbosity (the default is low since 2.3.0).
    a.config.set("session.verbosity", Some(json!("medium")));
    let sid = busy_fixture(&mut a);
    a.on_event(busy_ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(busy_ev(
        "session.reasoning.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    a.on_event(busy_ev("session.reasoning.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "delta": "**Planning the tests**\n\nFirst"})));
    let lines = render(&mut a, 100, 40);
    // Thinking shows once: in the status line, with the thought's title, between blank rows.
    let rows: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("Thinking"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(rows.len(), 1, "{}", lines.join("\n"));
    assert!(
        lines[rows[0]]
            .trim()
            .starts_with("⋯ Thinking: Planning the tests… (12s"),
        "{}",
        lines.join("\n")
    );
    assert!(
        lines[rows[0] - 1].trim().is_empty() && lines[rows[0] + 1].trim().is_empty(),
        "{}",
        lines.join("\n")
    );
    // Once the thought completes, the transcript shows it as usual.
    a.on_event(busy_ev("session.reasoning.ended", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "text": "**Planning the tests**\n\nFirst"})));
    a.on_event(busy_ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    let lines = render(&mut a, 100, 40);
    assert!(
        contains(&lines, "+ Thought: Planning the tests"),
        "{}",
        lines.join("\n")
    );
    assert!(
        !lines.iter().any(|l| l.contains("Thinking")),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn busy_status_animated_spinner() {
    let mut a = app();
    a.config.set("animations", Some(json!(true)));
    busy_fixture(&mut a);
    let lines = render(&mut a, 100, 40);
    let row = busy_row(&lines);
    let glyph = row.trim().chars().next().unwrap().to_string();
    assert!(
        crate::ui::text::SPINNER_FRAMES.contains(&glyph.as_str()),
        "{row}"
    );
}

#[test]
fn busy_turn_from_submit_until_idle() {
    let mut a = app();
    let sid = session(&mut a);
    a.turn_begin(&sid);
    let lines = render(&mut a, 100, 40);
    assert!(contains(&lines, "⋯ Sending… (0s)"), "{}", lines.join("\n"));
    a.turn_acked(&sid, true, false);
    assert!(a.busy[&sid].acked.is_some());
    // A failed submission while idle ends the turn.
    a.turn_acked(&sid, false, false);
    assert!(a.busy.is_empty());
    // Acknowledged turns whose execution never starts are dropped.
    a.turn_begin(&sid);
    a.busy.get_mut(&sid).unwrap().acked = Some(a.now() - super::busy::STALE_MS - 1);
    a.tick();
    assert!(a.busy.is_empty());
    // A run observed without a turn (resumed session) is adopted.
    a.store.active.insert(sid.clone(), true);
    a.tick();
    assert!(a.busy.contains_key(&sid));
}

/// `service.restart` (`/restart`) exists only with a managed service (`...(client.restart ? [...] : [])`).
#[test]
fn service_restart_only_when_managed() {
    let mut a = app();
    assert!(!a.commands().iter().any(|c| c.id == "service.restart"));
    assert!(!a.run_command("service.restart", None));
    let (hooks, _) = managed("http://127.0.0.1:2");
    a.opts.service = Some(hooks);
    let cmds = a.commands();
    let pos = |id: &str| cmds.iter().position(|c| c.id == id).unwrap();
    let c = &cmds[pos("service.restart")];
    assert_eq!(
        (c.title.as_str(), c.group, c.slash),
        ("Restart service", "System", Some("restart"))
    );
    // Between "Pair device" and "Reload configuration", as upstream lists it.
    assert_eq!(pos("service.restart"), pos("server.pair") + 1);
    assert_eq!(pos("location.reload"), pos("service.restart") + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_restart_toasts_and_moves_client() {
    let (tx, mut rx) = unbounded_channel();
    let mut a = app();
    a.tx = tx;
    let session_id = session(&mut a);
    let (hooks, calls) = managed("http://127.0.0.1:3");
    a.opts.service = Some(hooks);
    a.run_command("help.show", None);
    assert!(!a.dialogs.is_empty());
    assert!(a.run_command("service.restart", None));
    assert!(a.dialogs.is_empty());
    let t = a.toast.clone().unwrap();
    assert_eq!(
        (t.variant.as_str(), t.message.as_str(), t.duration),
        ("info", "Restarting service…", 30000)
    );
    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let AppMsg::Apply(f) = msg else {
        panic!("expected apply")
    };
    f(&mut a);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        a.store.messages.contains_key(&session_id),
        "reconnecting must preserve the current session transcript"
    );
    let t = a.toast.clone().unwrap();
    assert_eq!(
        (t.variant.as_str(), t.message.as_str()),
        ("success", "Service restarted")
    );
    assert_eq!(a.client.base(), "http://127.0.0.1:3");
}

/// `<Reconnecting managed>`: a managed service says it is restarting, otherwise the connection is lost.
#[test]
fn reconnecting_banner_managed_text() {
    let mut a = app();
    a.connection = crate::api::sse::ConnStatus::Reconnecting;
    a.ever_connected = true;
    a.connection_since = std::time::Instant::now() - std::time::Duration::from_secs(2);
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "Connection lost…"), "{}", lines.join("\n"));
    assert!(contains(
        &lines,
        "Reconnecting to the server automatically."
    ));
    let (hooks, _) = managed("http://127.0.0.1:2");
    a.opts.service = Some(hooks);
    let lines = render(&mut a, 100, 30);
    assert!(
        contains(&lines, "Restarting service…"),
        "{}",
        lines.join("\n")
    );
    assert!(contains(&lines, "Your session will resume automatically."));
}

/// OpenTUI's `MacOSScrollAccel`: 1 line for a tick that starts a streak or follows within 6 ms,
/// more the tighter the streak, at most 6; a pause over 150 ms starts over.
#[test]
fn wheel_acceleration_follows_opentui() {
    let mut w = input::Wheel::default();
    assert_eq!(w.tick(1_000), 1.0);
    assert_eq!(w.tick(1_003), 1.0);
    let m = w.tick(1_100);
    assert!(
        (m - (1.0 + 0.8 * ((1.0f64 / 3.0).exp() - 1.0))).abs() < 1e-9,
        "{m}"
    );
    let m = w.tick(1_120);
    assert!(
        (m - (1.0 + 0.8 * ((100.0 / 60.0 / 3.0f64).exp() - 1.0))).abs() < 1e-9,
        "{m}"
    );
    for t in [1_130, 1_140, 1_150] {
        w.tick(t);
    }
    assert_eq!(w.tick(1_160), 6.0);
    assert_eq!(w.tick(1_400), 1.0);
}

/// Wheel ticks move `scroll.speed` lines, fractions carrying over within one direction; with
/// `scroll.acceleration` a fast streak moves further.
#[test]
fn wheel_scroll_speed_and_acceleration() {
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut app = super::perf::perf_app();
    let sid = super::perf::long_session(&mut app, 8);
    term.draw(|f| app.draw(f)).unwrap();
    app.transcript_complete();
    let pos = |app: &App| app.views.get(&sid).unwrap().scroll_from_bottom;
    app.wheel_scroll(true);
    assert_eq!(pos(&app), 3);
    app.wheel_scroll(false);
    assert_eq!(pos(&app), 0);
    app.config = crate::config::Config::from_value(
        json!({ "tabs": { "mode": "off" }, "scroll": { "speed": 0.5 } }),
    );
    let moves: Vec<usize> = (0..4)
        .map(|_| {
            app.wheel_scroll(true);
            pos(&app)
        })
        .collect();
    assert_eq!(moves, [0, 1, 1, 2]);
    // Turning around drops the remainder.
    app.wheel_scroll(false);
    app.wheel_scroll(false);
    assert_eq!(pos(&app), 1);
    app.config = crate::config::Config::from_value(
        json!({ "tabs": { "mode": "off" }, "scroll": { "acceleration": true } }),
    );
    app.wheel = Default::default();
    app.views.get_mut(&sid).unwrap().scroll_from_bottom = 0;
    let mut t = 10_000;
    for _ in 0..8 {
        app.clock = Some(t);
        app.wheel_scroll(true);
        t += 10;
    }
    assert!(pos(&app) > 30, "a fast streak moved {} lines", pos(&app));
}

/// Scrollback paging by keyboard: pageup/pagedown move by half the transcript
/// height (`session.page.up/down`), ctrl+alt+d/u by a quarter, clamped at the
/// top; the rendered frame follows the scroll position.
#[test]
fn page_keys_scroll_the_transcript_and_back() {
    let mut a = super::perf::perf_app();
    let sid = super::perf::long_session(&mut a, 8);
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    a.transcript_complete();
    let _ = a.view(&sid);
    let h = a.transcript_rect.height as usize;
    assert!(h >= 8, "transcript height {h}");
    let pos = |app: &App| app.views.get(&sid).unwrap().scroll_from_bottom;
    assert_eq!(pos(&a), 0);
    let frame_text = |app: &mut App| render(app, 100, 30).join("\n");
    let bottom = frame_text(&mut a);
    a.on_key(Stroke::key("pageup"));
    assert_eq!(pos(&a), (h / 2).max(1), "page up moves half a page");
    let page1 = frame_text(&mut a);
    assert_ne!(page1, bottom, "frame follows the scroll position");
    a.on_key(Stroke::key("pageup"));
    assert_eq!(pos(&a), 2 * (h / 2).max(1));
    a.on_key(Stroke::key("pagedown"));
    assert_eq!(pos(&a), (h / 2).max(1), "page down returns one page");
    // Half-page down keybind is ctrl+alt+d.
    let mut half = Stroke::key("d");
    half.ctrl = true;
    half.meta = true;
    a.on_key(half);
    assert_eq!(
        pos(&a),
        (h / 2).max(1) - (h / 4).max(1),
        "half page down moves a quarter page"
    );
    a.on_key(Stroke::key("pagedown"));
    assert_eq!(pos(&a), 0, "clamped back at the bottom");
    let _ = term;
}

/// opencode-rs's own: with text in the prompt, Home and End move to the current line's start and end; an empty prompt leaves
/// them to `session.first`/`session.last`.
#[test]
fn home_and_end_move_within_the_prompt_line_when_it_has_text() {
    let mut a = app();
    let sid = session(&mut a);
    a.editor.insert("first line\nsecond");
    render(&mut a, 100, 12);
    a.on_key(Stroke::key("home"));
    assert_eq!(a.editor.cursor, "first line\n".len());
    a.on_key(Stroke::key("kpend"));
    assert_eq!(a.editor.cursor, a.editor.text.len());
    a.editor.cursor = 0;
    a.on_key(Stroke::key("end"));
    assert_eq!(a.editor.cursor, "first line".len());
    assert_eq!(
        a.views.get(&sid).map_or(0, |v| v.scroll_from_bottom),
        0,
        "the transcript stays put"
    );
    // Empty prompt: Home scrolls the transcript to the first message, as upstream.
    a.editor.clear();
    a.on_key(Stroke::key("home"));
    assert!(a.views.get(&sid).is_some_and(|v| v.scroll_from_bottom > 0));
    assert!(a.editor.is_empty());
}
