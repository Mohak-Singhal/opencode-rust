use super::*;

// app-lifecycle.test.tsx (2.3.0, #63321; 2.3.1, #63759): the footer measures tokens/s from the first streamed token
// and no longer shows the time to first token after it.
#[test]
fn footer_leaves_out_time_to_first_token() {
    let mut a = app();
    let id = session(&mut a);
    let msgs: Vec<Message> = serde_json::from_value(json!([
        {"id":"msg_0002","type":"user","text":"Current input","time":{"created":1000}},
        {"id":"msg_0003","type":"assistant","agent":"build","model":{"id":"claude-sonnet","providerID":"anthropic"},
         "time":{"created":2000,"firstToken":2500,"streamed":3000,"completed":5000},"finish":"stop",
         "tokens":{"input":0,"output":20,"reasoning":0,"cache":{"read":0,"write":0}},
         "content":[{"type":"text","text":"Original answer"}]}
    ]))
    .unwrap();
    a.store.messages.insert(id, msgs);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(contains(&lines, "4.0s · 40.0 tok/s"), "{joined}");
    assert!(!joined.contains("ttft"), "{joined}");
}

#[test]
fn home_wide_logo_and_prompt() {
    let mut a = app();
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(
        joined.contains("█▀▀█ █▀▀█ █▀▀█ █▀▀▄ █▀▀▀ █▀▀█ █▀▀█ █▀▀█"),
        "{joined}"
    );
    assert!(joined.contains("▀▀▀▀ █▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀"));
    assert!(
        joined.contains("█  █ █  █ █▀▀▀ █  █ █    █  █ █  █ █▀▀▀"),
        "{joined}"
    );
    assert!(
        contains(
            &lines,
            "┃  Ask anything… \"What is the tech stack of this project?\""
        ),
        "{joined}"
    );
    assert!(
        contains(&lines, "┃  Build · Claude Sonnet 4.5 Anthropic"),
        "{joined}"
    );
    assert!(contains(&lines, "╹▀▀▀"));
    assert!(
        contains(&lines, "shift+tab agents  ctrl+p commands"),
        "{joined}"
    );
    assert!(contains(&lines, "2.0.26"));
    // The upstream logo is 39 cells wide in 100 columns.
    let row = lines.iter().find(|l| l.contains("█▀▀█ █▀▀█")).unwrap();
    assert_eq!(
        row.chars().position(|c| c == '█').unwrap(),
        (100u16 - 39).div_ceil(2) as usize
    );
}

#[test]
fn home_narrow_stacked_logo() {
    let mut a = app();
    let lines = render(&mut a, 40, 24);
    let joined = lines.join("\n");
    assert!(joined.contains("█▀▀█ █▀▀█ █▀▀█ █▀▀▄\n"), "{joined}");
    assert!(joined.contains("▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀"), "{joined}");
    // Narrow: agent label and provider hidden.
    assert!(contains(&lines, "┃ Claude Sonnet 4.5"), "{joined}");
    assert!(!contains(&lines, "shift+tab agents"));
}

#[test]
fn home_logo_matches_upstream_width_breakpoints() {
    let mut tiny = app();
    let tiny_lines = render(&mut tiny, 21, 24);
    assert!(contains(&tiny_lines, "█▀▀█"));
    assert!(!contains(&tiny_lines, "█▀▀▄"));

    let mut narrow = app();
    let narrow_lines = render(&mut narrow, 22, 24);
    assert!(contains(&narrow_lines, "█▀▀▄"));

    let mut wide = app();
    let wide_lines = render(&mut wide, 44, 24);
    assert!(
        wide_lines.iter().any(|line| line.contains("█▀▀▄ █▀▀▀")),
        "{}",
        wide_lines.join("\n")
    );
}

#[test]
fn home_tiny_go_logo() {
    let mut a = app();
    let lines = render(&mut a, 20, 14);
    assert!(contains(&lines, "█▀▀█"));
    assert!(!contains(&lines, "█▀▀▄"));
}

#[test]
fn session_transcript_narrow() {
    let mut a = app();
    // These rows show at medium verbosity (the default is low since 2.3.0).
    a.config.set("session.verbosity", Some(json!("medium")));
    session(&mut a);
    let lines = render(&mut a, 80, 60);
    let joined = lines.join("\n");
    assert!(contains(&lines, "┃  Fix the bug in parser.ts"), "{joined}");
    assert!(contains(&lines, " file  src/parser.ts"), "{joined}");
    assert!(
        contains(&lines, "+ Thought: Inspecting parser · 2.4s"),
        "{joined}"
    );
    assert!(contains(&lines, "→ Explored: 1 read, 1 search"), "{joined}");
    assert!(contains(&lines, "┃  $ bun test"), "{joined}");
    assert!(contains(&lines, "┃  3 pass"), "{joined}");
    assert!(contains(&lines, "┃  ← Edit src/parser.ts"), "{joined}");
    assert!(contains(&lines, "2 - b"), "{joined}");
    assert!(contains(&lines, "2 + c"), "{joined}");
    assert!(contains(&lines, "✓ lint [count=2]"), "{joined}");
    assert!(contains(&lines, "I fixed the bug."), "{joined}");
    assert!(contains(&lines, "- updated parser"), "{joined}");
    assert!(
        contains(&lines, "Build · Claude Sonnet 4.5 · 1m 12s · 3000.0 tok/s"),
        "{joined}"
    );
    // Session prompt shows no placeholder and the usage in the footer.
    assert!(contains(&lines, "○ 12k"), "{joined}");
    // No sidebar at 80 columns.
    assert!(!contains(&lines, "Fix parser bug"));
}

#[test]
fn session_wide_with_sidebar_and_split_diff() {
    let mut a = app();
    // These rows show at medium verbosity (the default is low since 2.3.0).
    a.config.set("session.verbosity", Some(json!("medium")));
    session(&mut a);
    let lines = render(&mut a, 170, 70);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Fix parser bug"), "{joined}");
    assert!(contains(&lines, "Context"), "{joined}");
    assert!(contains(&lines, "12,300 tokens"), "{joined}");
    assert!(contains(&lines, "6% used"));
    assert!(contains(&lines, "$0.12 spent"));
    // Split diff: both sides on one row.
    let row = lines.iter().find(|l| l.contains("- b")).unwrap();
    assert!(row.contains("+ c"), "{row}");
}

#[test]
fn thinking_show_mode_and_verbosity_low() {
    let mut a = app();
    // These rows show at medium verbosity (the default is low since 2.3.0).
    a.config.set("session.verbosity", Some(json!("medium")));
    session(&mut a);
    a.config.set("session.thinking", Some(json!("show")));
    let lines = render(&mut a, 80, 60);
    assert!(contains(&lines, "┃ Thought: 2.4s"), "{}", lines.join("\n"));
    a.config.set("session.thinking", Some(json!("hide")));
    a.config.set("session.verbosity", Some(json!("low")));
    let lines = render(&mut a, 80, 60);
    assert!(
        contains(&lines, "+ 1 command, 1 edit, 1 thought, 1 read, 2 tools"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn palette_dialog() {
    let mut a = app();
    a.on_key(Stroke::ctrl("p"));
    assert_eq!(a.dialogs.len(), 1);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Commands"), "{joined}");
    assert!(contains(&lines, "esc"));
    assert!(contains(&lines, "Search commands"));
    assert!(contains(&lines, "Suggested"));
    assert!(contains(&lines, "Switch model"), "{joined}");
    assert!(contains(&lines, "ctrl+x m"), "{joined}");
    assert!(contains(&lines, "Open diff viewer"), "{joined}");
    // Title at x = dialog left + 4.
    let row = lines.iter().find(|l| l.contains("Commands")).unwrap();
    assert_eq!(row.find("Commands").unwrap(), (100 - 60) / 2 + 4);
    // Typing filters.
    for c in "theme".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let lines = render(&mut a, 100, 40);
    assert!(contains(&lines, "Switch theme"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("escape"));
    assert!(a.dialogs.is_empty());
}

#[test]
fn leader_sequences() {
    let mut a = app();
    session(&mut a);
    a.on_key(Stroke::ctrl("x"));
    assert_eq!(a.pending_keys.len(), 1);
    a.on_key(Stroke::key("n"));
    assert_eq!(a.route, Route::Home);
    assert!(a.pending_keys.is_empty());
    // Leader then an unbound key: typed into the prompt.
    a.on_key(Stroke::ctrl("x"));
    a.on_key(Stroke::key("z"));
    assert_eq!(a.editor.text, "z");
    // Leader then escape clears without typing.
    a.on_key(Stroke::ctrl("x"));
    a.on_key(Stroke::key("escape"));
    assert!(a.pending_keys.is_empty());
    assert_eq!(a.editor.text, "z");
}

/// A hand-edited `leader.timeout` too large for `Instant` used to panic on the leader key.
#[test]
fn huge_leader_timeout_does_not_overflow() {
    let mut a = app();
    a.config.set("leader", Some(json!({ "timeout": 1e300 })));
    a.keybinds = a.config.keybinds();
    a.on_key(Stroke::ctrl("x"));
    assert_eq!(a.pending_keys.len(), 1);
    a.tick();
    assert_eq!(a.pending_keys.len(), 1);
    a.on_key(Stroke::key("escape"));
    assert!(a.pending_keys.is_empty());
}

/// Agent colors come from the server's agent catalog and are parsed on every frame (prompt bar);
/// a non-ASCII value used to panic in the hex parser in every attached TUI at once.
#[test]
fn non_ascii_agent_color_renders() {
    let mut a = app();
    session(&mut a);
    if let Some(agents) = a.store.location_mut("/work/proj").agents.as_mut() {
        agents[0].color = Some("#aé1234".into());
    }
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "Build"), "{}", lines.join("\n"));
}

#[test]
fn prompt_typing_shell_mode_and_clear() {
    let mut a = app();
    a.on_key(Stroke::key("!"));
    assert!(a.editor.shell);
    let lines = render(&mut a, 100, 30);
    assert!(
        contains(&lines, "Run a command… \""),
        "{}",
        lines.join("\n")
    );
    assert!(contains(&lines, "esc exit shell mode"));
    assert!(contains(&lines, "Shell"));
    a.on_key(Stroke::key("escape"));
    assert!(!a.editor.shell);
    for c in "hello".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert_eq!(a.editor.text, "hello");
    a.on_key(Stroke::ctrl("c"));
    assert_eq!(a.editor.text, "");
    // ctrl+c on an empty prompt exits.
    a.on_key(Stroke::ctrl("c"));
    assert!(a.quit);
}

#[test]
fn slash_autocomplete() {
    let mut a = app();
    a.on_key(Stroke::key("/"));
    let ac = a.autocomplete.clone().expect("autocomplete open");
    assert_eq!(ac.mode, "command");
    assert!(ac.items.iter().any(|i| i.display.trim() == "/models"));
    for c in "them".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let ac = a.autocomplete.clone().unwrap();
    assert_eq!(ac.items[0].display.trim(), "/themes");
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "/themes"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("return"));
    assert!(a.autocomplete.is_none());
    assert_eq!(a.dialogs.last().map(|d| d.purpose.as_str()), Some("theme"));
}

#[test]
fn permission_prompt() {
    let mut a = app();
    let sid = session(&mut a);
    a.store.permissions.insert(
        sid.clone(),
        vec![PermissionRequest {
            id: "per_1".into(),
            session_id: sid.clone(),
            action: "bash".into(),
            resources: vec!["rm -rf build".into()],
            save: Some(vec!["rm *".into()]),
            metadata: Some(json!({"command": "rm -rf build"})),
            ..Default::default()
        }],
    );
    let lines = render(&mut a, 100, 50);
    let joined = lines.join("\n");
    assert!(contains(&lines, "△ Permission required"), "{joined}");
    assert!(contains(&lines, "$ rm -rf build"), "{joined}");
    assert!(
        contains(&lines, " Allow once   Always allow   Reject "),
        "{joined}"
    );
    assert!(
        contains(&lines, "ctrl+f fullscreen  ⇆ select  enter confirm"),
        "{joined}"
    );
    a.on_key(Stroke::key("right"));
    let lines = render(&mut a, 100, 50);
    assert!(
        contains(
            &lines,
            "This will always allow the following patterns for this project."
        ),
        "{}",
        lines.join("\n")
    );
    assert!(contains(&lines, "- rm *"));
}

#[test]
fn form_prompt() {
    let mut a = app();
    let sid = session(&mut a);
    a.store.forms.insert(
        sid.clone(),
        vec![(
            FormInfo {
                id: "frm_1".into(),
                session_id: sid.clone(),
                title: "Setup".into(),
                fields: vec![
                    json!({"key":"lang","type":"string","title":"Language","description":"Which language?","options":[{"value":"ts","label":"TypeScript"},{"value":"rs","label":"Rust"}],"custom":true}),
                    json!({"key":"tests","type":"boolean","title":"Tests"}),
                ],
                ..Default::default()
            },
            None,
        )],
    );
    let lines = render(&mut a, 100, 50);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Setup"), "{joined}");
    assert!(contains(&lines, "Language  Tests  Submit"), "{joined}");
    assert!(contains(&lines, "Which language?"));
    assert!(contains(&lines, "1. TypeScript"));
    assert!(contains(&lines, "3. Type your own answer"));
    assert!(
        contains(&lines, "⇆ tab  ↑↓ select  enter confirm  esc dismiss"),
        "{joined}"
    );
    a.on_key(Stroke::key("2"));
    let ui = a.form_ui.clone().unwrap();
    assert_eq!(ui.answers.get("lang"), Some(&json!("rs")));
    assert_eq!(ui.tab, 1);
}

#[test]
fn toast_rendering() {
    let mut a = app();
    a.toast(Toast::new("error", "Something failed badly").title("Failed to load theme: x"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Failed to load theme: x"), "{joined}");
    assert!(contains(&lines, "Something failed badly"));
    let row = lines
        .iter()
        .find(|l| l.contains("Something failed"))
        .unwrap();
    assert!(row.trim_end().ends_with('┃'));
}

#[test]
fn model_and_settings_dialogs() {
    let mut a = app();
    a.run_command("model.list", None);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Select model"), "{joined}");
    assert!(contains(&lines, "Anthropic"));
    assert!(
        contains(&lines, "● Claude Sonnet 4.5") || contains(&lines, "●    Claude Sonnet 4.5"),
        "{joined}"
    );
    a.close_dialog();
    a.run_command("opencode.settings", None);
    let lines = render(&mut a, 100, 60);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Settings"), "{joined}");
    assert!(contains(&lines, "Appearance"));
    assert!(contains(&lines, "change ←/→"), "{joined}");
}

#[test]
fn streaming_events_update_view() {
    let mut a = app();
    let sid = session(&mut a);
    let ev = |kind: &str, data: serde_json::Value| Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80000,
        kind: kind.into(),
        data,
        ..Default::default()
    };
    a.on_event(ev("session.execution.started", json!({"sessionID": sid})));
    a.on_event(ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    a.on_event(ev("session.text.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "delta": "Streaming reply"})));
    let lines = render(&mut a, 80, 60);
    assert!(contains(&lines, "Streaming reply"), "{}", lines.join("\n"));
    assert!(contains(&lines, "esc interrupt"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("escape"));
    let lines = render(&mut a, 80, 60);
    assert!(contains(&lines, "esc again to interrupt"));
}

#[test]
fn double_escape_interrupts_a_stream_and_preserves_the_queued_prompt() {
    // Scripted keystroke scenario: text typed during streaming queues in the
    // editor; first esc arms the interrupt hint, second esc fires it (counter
    // resets), and the queued prompt survives the interrupted settle.
    let mut a = app();
    let sid = session(&mut a);
    let ev = |kind: &str, data: serde_json::Value| Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80000,
        kind: kind.into(),
        data,
        ..Default::default()
    };
    a.on_event(ev("session.execution.started", json!({"sessionID": sid})));
    a.on_event(ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    a.on_event(ev("session.text.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "delta": "Streaming reply"})));
    for c in "queued".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert_eq!(a.editor.text, "queued");
    let lines = render(&mut a, 80, 60);
    assert!(contains(&lines, "esc interrupt"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.interrupt, 1, "first esc arms the interrupt");
    let lines = render(&mut a, 80, 60);
    assert!(
        contains(&lines, "esc again to interrupt"),
        "{}",
        lines.join("\n")
    );
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.interrupt, 0, "second esc fires the interrupt and disarms");
    assert_eq!(a.editor.text, "queued", "queued prompt survives");
    a.on_event(ev(
        "session.execution.interrupted",
        json!({"sessionID": sid, "reason": "user"}),
    ));
    let lines = render(&mut a, 80, 60);
    assert!(
        !lines.iter().any(|l| l.contains("to interrupt")),
        "busy hint gone after settle: {}",
        lines.join("\n")
    );
    assert_eq!(a.editor.text, "queued", "queued prompt survives the settle");
}

#[test]
fn submit_while_streaming_queues_the_prompt() {
    // Enter during streaming admits the prompt optimistically to the pending
    // queue (editor clears immediately) instead of sending it mid-turn.
    let mut a = app();
    let sid = session(&mut a);
    let ev = |kind: &str, data: serde_json::Value| Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80000,
        kind: kind.into(),
        data,
        ..Default::default()
    };
    a.on_event(ev("session.execution.started", json!({"sessionID": sid})));
    a.on_event(ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    a.on_event(ev("session.text.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "delta": "Streaming reply"})));
    for c in "next prompt".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert_eq!(a.editor.text, "next prompt");
    a.on_key(Stroke::key("return"));
    assert_eq!(a.editor.text, "", "editor clears on submit");
    let pending = a.store.pending.get(&sid).cloned().unwrap_or_default();
    assert_eq!(pending.len(), 1, "one queued prompt admitted: {pending:?}");
    assert_eq!(
        pending[0].payload.get("text").and_then(|t| t.as_str()),
        Some("next prompt")
    );
}

#[test]
fn queued_submit_renders_pending_row_then_clears_on_delivery() {
    // Submit-flow golden (Phase 9 H7): typing during streaming and pressing
    // Enter queues the prompt — the pending row renders in-frame while the
    // editor is already clear — and delivery of that user message (the
    // server echo arriving via apply_messages) clears the pending row,
    // leaving the prompt as a real transcript user message.
    let mut a = app();
    let sid = session(&mut a);
    let ev = |kind: &str, data: serde_json::Value| Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80000,
        kind: kind.into(),
        data,
        ..Default::default()
    };
    a.on_event(ev("session.execution.started", json!({"sessionID": sid})));
    a.on_event(ev("session.step.started", json!({"sessionID": sid, "assistantMessageID": "msg_9", "agent": "build", "model": {"id":"claude-sonnet","providerID":"anthropic"}, "started": 80000})));
    a.on_event(ev(
        "session.text.started",
        json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0}),
    ));
    a.on_event(ev("session.text.delta", json!({"sessionID": sid, "assistantMessageID": "msg_9", "ordinal": 0, "delta": "Streaming reply"})));
    for c in "next prompt".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    assert_eq!(a.editor.text, "", "editor clears on submit");
    let pending = a.store.pending.get(&sid).cloned().unwrap_or_default();
    assert_eq!(pending.len(), 1, "one queued prompt admitted: {pending:?}");
    let lines = render(&mut a, 80, 18);
    assert_eq!(
        format!("{}\n", normalize_submit_frame(&lines)),
        include_str!("../goldens/queued-submit-pending.txt"),
        "queued-submit pending frame changed"
    );
    assert!(
        contains(&lines, "next prompt"),
        "queued prompt renders as a pending row while streaming:\n{}",
        lines.join("\n")
    );
    // Delivery: the server echoes the queued prompt as a real user message
    // carrying the pending item's id; apply_messages clears the pending row.
    let item_id = pending[0].id.clone();
    let fetched: Vec<crate::api::types::Message> = serde_json::from_value(json!([
        { "id": item_id, "type": "user", "text": "next prompt", "time": { "created": 90000 } }
    ]))
    .unwrap();
    a.store.apply_messages(&sid, fetched, None);
    assert!(
        a.store.pending.get(&sid).is_none_or(Vec::is_empty),
        "pending row cleared on delivery"
    );
    let lines = render(&mut a, 80, 18);
    assert_eq!(
        format!("{}\n", normalize_submit_frame(&lines)),
        include_str!("../goldens/queued-submit-delivered.txt"),
        "queued-submit delivered frame changed"
    );
    assert!(
        contains(&lines, "next prompt"),
        "delivered prompt is a transcript user message:\n{}",
        lines.join("\n")
    );
}
