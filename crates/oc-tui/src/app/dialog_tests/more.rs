use super::*;

#[test]
fn export_result_close_button() {
    let mut a = app();
    let mut td = crate::ui::dialog::TextDialog::new(
        "Session exported",
        vec![crate::ui::text::SLine::new(vec![crate::ui::text::seg(
            "/tmp/x.md",
            ratatui::style::Style::default(),
        )])],
    );
    td.button = Some("Close".into());
    a.open_dialog(crate::ui::dialog::Dialog::text("export-result", td));
    let lines = render(&mut a, 100, 30);
    let b = row(&lines, "Close");
    assert_eq!(col(b, "Close") + 5 + 3, 77, "{b:?}");
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty());
}

#[test]
fn fork_pending_view_uses_the_list_inset() {
    let mut a = app();
    let _sid = session(&mut a);
    a.open_fork(Some("msg_x".into()));
    let lines = render(&mut a, 100, 30);
    // Large dialog at x=6: "Fork session" and the spinner at the list inset of 4, `esc` 4 in from the right.
    let title = row(&lines, "Fork session");
    assert_eq!(col(title, "Fork session"), 10);
    assert_eq!(col(title, "esc") + 3, 90);
    let y = lines
        .iter()
        .position(|l| l.contains("Fork session"))
        .unwrap();
    assert!(lines[y + 1].chars().skip(6).take(88).all(|c| c == ' '));
    // Animations are off in tests, so the spinner is `⋯`.
    assert_eq!(
        col(&lines[y + 2], "\u{22ef} Forking session\u{2026}"),
        10,
        "{}",
        lines[y + 2]
    );
    assert_eq!(a.dialogs.len(), 1);
}

#[test]
fn execute_detail_dialog() {
    let mut a = app();
    let sid = session(&mut a);
    let m: Message = serde_json::from_value(json!({
        "id": "msg_x", "type": "assistant", "agent": "build", "time": {"created": 1000},
        "content": [{"type": "tool", "id": "call_x", "name": "execute",
            "state": {"status": "completed", "input": {"code": "const a = 1\nreturn a"},
                      "content": [{"type": "text", "text": "{\"a\":1}\n\nLogs:\nhello"}]},
            "time": {"created": 1000, "ran": 1100, "completed": 2300}}]
    }))
    .unwrap();
    a.store.messages.entry(sid.clone()).or_default().push(m);
    a.on_click(crate::ui::text::Click::Execute(
        "msg_x".into(),
        "call_x".into(),
    ));
    let lines = render(&mut a, 140, 40);
    let joined = lines.join("\n");
    // XLarge dialog at x=12: header at the inset of 3, status before `esc` (gap 2).
    let header = row(&lines, "execute");
    assert_eq!(col(header, "execute"), 15, "{joined}");
    assert!(header.contains("Completed · 1.2s  esc"), "{joined}");
    assert_eq!(col(row(&lines, "Code"), "Code"), 15);
    assert!(contains(&lines, "1 const a = 1"), "{joined}");
    assert!(contains(&lines, "2 return a"), "{joined}");
    // The compact JSON result is shown indented (`formatExecuteOutput`).
    assert!(contains(&lines, "1 {"), "{joined}");
    assert!(contains(&lines, "2   \"a\": 1"), "{joined}");
    assert!(contains(&lines, "3 }"), "{joined}");
    assert_eq!(col(row(&lines, "Logs:"), "Logs:"), 17, "{joined}");
    assert!(
        contains(&lines, "scroll ↑/↓  copy code c  copy output o  back esc"),
        "{joined}"
    );
    a.on_key(Stroke::key("c"));
    assert_eq!(clipboard().as_deref(), Some("const a = 1\nreturn a"));
    let lines = render(&mut a, 140, 40);
    assert!(
        contains(&lines, "scroll ↑/↓  ✓ copied  copy output o  back esc"),
        "{}",
        lines.join("\n")
    );
    a.on_key(Stroke::key("escape"));
    assert!(a.dialogs.is_empty());
}

#[test]
fn plugins_dialog() {
    let mut a = app();
    a.run_command("plugins.list", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(contains(&lines, "No items available"), "{joined}");
    assert!(
        row(&lines, "show internal").contains("show internal ctrl+a"),
        "{joined}"
    );
    // ctrl+a shows the built-in (internal) TUI entries.
    a.on_key(Stroke::ctrl("a"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(
        contains(&lines, "TUI")
            && contains(&lines, "opencode.btw")
            && contains(&lines, "opencode.sidebar.limit"),
        "{joined}"
    );
    assert!(
        row(&lines, "hide internal ctrl+a")
            .trim_end()
            .ends_with("disable enter"),
        "{joined}"
    );
    // Enter disables the focused built-in for this run.
    a.on_key(Stroke::key("return"));
    assert!(!a.builtin_active("opencode.btw"));
    let lines = render(&mut a, 100, 30);
    assert!(
        row(&lines, "opencode.btw").trim_end().ends_with("inactive"),
        "{}",
        lines.join("\n")
    );
    assert!(
        row(&lines, "hide internal ctrl+a")
            .trim_end()
            .ends_with("enable enter")
    );
    assert!(!a.commands().iter().any(|c| c.id == "session.aside"));
    a.on_key(Stroke::key("return"));
    assert!(a.builtin_active("opencode.btw"));
    // Server plugins: a failed one shows its error.
    a.plugins.server = Some(vec![
        json!({"id": "acme", "source": {"type": "package", "target": "acme@1.0.0", "version": "1.0.0", "outdated": true}, "features": {"server": true}, "state": {"status": "active"}}),
        // A package without a server part runs nothing there (2.2): not listed.
        json!({"id": "tui-only", "source": {"type": "package", "target": "tui-only@1.0.0", "version": "1.0.0"}, "features": {"tui": true}, "state": {"status": "active"}}),
        json!({"id": "broken", "source": {"type": "local", "path": "/work/proj/plugin.ts"}, "features": {}, "state": {"status": "failed", "error": "boom", "ref": "ref_1"}}),
    ]);
    a.on_key(Stroke::ctrl("a"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(
        row(&lines, "acme")
            .trim_end()
            .ends_with("1.0.0, update available"),
        "{joined}"
    );
    assert!(
        row(&lines, "broken").trim_end().ends_with("failed, local"),
        "{joined}"
    );
    assert!(!joined.contains("tui-only"), "{joined}");
    assert!(
        row(&lines, "check for updates").contains("check for updates ctrl+r"),
        "{joined}"
    );
    a.on_key(Stroke::key("down"));
    let lines = render(&mut a, 100, 30);
    assert!(
        row(&lines, "show internal ctrl+a")
            .trim_end()
            .ends_with("view error enter"),
        "{}",
        lines.join("\n")
    );
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let y = lines
        .iter()
        .position(|l| l.contains("Server plugin error"))
        .unwrap_or_else(|| panic!("{joined}"));
    assert!(lines[y].contains("esc"));
    assert!(lines[y + 1].contains("plugin.ts"), "{joined}");
    assert!(lines[y + 3].contains("boom"), "{joined}");
    assert!(contains(&lines, "Reference: ref_1"), "{joined}");
    assert!(
        contains(&lines, "investigate i  copy details c"),
        "{joined}"
    );
    a.on_key(Stroke::key("c"));
    let copied = clipboard().unwrap();
    assert!(
        copied.starts_with(
            "Server plugin error\nPlugin: broken\nStatus: failed\nRuntime: server\nSource: "
        ),
        "{copied}"
    );
    assert!(
        copied.ends_with("Error: boom\nReference: ref_1"),
        "{copied}"
    );
    a.on_key(Stroke::key("escape"));
    assert_eq!(
        a.dialogs.last().map(|d| d.purpose.as_str()),
        Some("plugins")
    );
}

#[test]
fn working_directory_menu_copy_path() {
    let mut a = app();
    session(&mut a);
    a.run_command("workspace.directory", None);
    let d = a.dialogs.last_mut().expect("working-directory dialog");
    assert_eq!(d.purpose, "working-directory");
    let sel = d.sel().expect("select");
    let values: Vec<&str> = sel.options.iter().map(|o| o.value.as_str()).collect();
    assert_eq!(
        values,
        vec!["location.copy", "location.open", "session.move"]
    );
    assert_eq!(sel.title, "Working directory");
    a.dialog_outcome(Outcome::Select("location.copy".into()));
    assert!(a.dialogs.is_empty());
    assert_eq!(clipboard().as_deref(), Some("/work/proj"));
}

#[test]
fn automations_dialog_opens_and_detail_lists_actions() {
    let mut a = app();
    session(&mut a);
    a.run_command("automations.list", None);
    let d = a.dialogs.last().expect("automations dialog");
    assert_eq!(d.purpose, "automations");

    let info: crate::api::AutomationInfo = serde_json::from_value(json!({
        "id": "aut_1", "name": "Nightly cleanup", "directory": "/work/proj",
        "trigger": {"type": "every", "every": "1 day"},
        "action": {"type": "prompt", "prompt": "clean up", "to": {"session": "ses_x"}},
        "tz": "UTC", "status": "active", "runCount": 2,
        "nextDueAt": 4102444800000.0, "lastRunAt": 1700000000000.0,
        "lastOutcome": "fired", "lastOutput": "Prompted ses_abc\nreport done"
    }))
    .unwrap();
    a.open_automation_detail(&info);
    let d = a.dialogs.last_mut().expect("detail dialog");
    assert_eq!(d.purpose, "automation");
    let sel = d.sel().unwrap();
    let values: Vec<&str> = sel.options.iter().map(|o| o.value.as_str()).collect();
    assert!(values.contains(&"pause"), "{values:?}");
    assert!(values.contains(&"run"), "{values:?}");
    assert!(values.contains(&"delete"), "{values:?}");
    assert!(values.contains(&"session:ses_abc"), "{values:?}");
    assert!(
        sel.options.iter().any(|o| o.title.contains("Every day")),
        "{values:?}"
    );
}

#[test]
fn retention_keeps_current_previous_two_and_permission_pending() {
    let mut a = app();
    session(&mut a);
    let msg = |id: &str| -> crate::api::types::Message {
        serde_json::from_value(json!({"id": id, "type": "user", "text": "hi"})).unwrap()
    };
    for sid in ["s1", "s2", "s3"] {
        a.store.messages.insert(sid.to_string(), vec![msg("m1")]);
        a.navigate(crate::app::Route::Session(sid.to_string()));
    }
    a.navigate(crate::app::Route::Session("s4".to_string()));
    // s1 fell out of the retained window (current + previous two, short).
    assert!(a.store.messages.get("s1").is_none_or(|m| m.is_empty()));
    assert!(!a.store.messages.get("s2").unwrap().is_empty());
    assert!(!a.store.messages.get("s3").unwrap().is_empty());

    // A permission-pending session is kept even outside the window.
    a.store.messages.insert("s1".to_string(), vec![msg("m1")]);
    a.store.permissions.insert(
        "s1".to_string(),
        vec![
            serde_json::from_value(json!({
                "id": "per_1", "sessionID": "s1", "permission": "edit", "patterns": ["x"],
                "metadata": {}, "always": [], "tool": {"messageID": "m1", "callID": "c1"}
            }))
            .unwrap(),
        ],
    );
    a.navigate(crate::app::Route::Session("s5".to_string()));
    assert!(!a.store.messages.get("s1").unwrap().is_empty());
}
