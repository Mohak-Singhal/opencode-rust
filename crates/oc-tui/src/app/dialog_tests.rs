//! Dialog layout (2.1's shared `DialogLayout`) and the 2.1 TUI quick wins, checked against
//! upstream 2.1.4 screen captures at 100x30.

use super::tests::{app, render, session};
use super::*;
use crate::keymap::Stroke;
use crate::ui::dialog::Outcome;
use serde_json::json;

fn row<'a>(lines: &'a [String], needle: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(needle))
        .map(|s| s.as_str())
        .unwrap_or_else(|| panic!("no row with {needle:?}:\n{}", lines.join("\n")))
}

fn col(line: &str, needle: &str) -> usize {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {line:?}"));
    crate::util::locale::width(&line[..byte])
}

/// The cells of a row under a medium dialog (x = 20..80 at 100 columns).
fn inside(line: &str) -> String {
    line.chars().skip(20).take(60).collect()
}

fn clipboard() -> Option<String> {
    crate::clipboard::TEST_CLIPBOARD.with(|c| c.borrow().clone())
}

#[test]
fn help_and_alert_use_the_dialog_inset() {
    let mut a = app();
    a.run_command("help.show", None);
    let lines = render(&mut a, 100, 30);
    // Medium dialog at x=20: title and body at the inset of 3, `esc/enter` and `ok` end 3 cells in.
    let title = row(&lines, "Help");
    assert_eq!(col(title, "Help"), 23);
    assert_eq!(col(title, "esc/enter") + 9, 77);
    assert_eq!(col(row(&lines, "Press ctrl+p"), "Press"), 23);
    let ok = row(&lines, " ok");
    assert_eq!(col(ok, "ok") + 2 + 3, 77, "{ok:?}");
    // Header, blank, two text rows, blank, button.
    let y = lines.iter().position(|l| l.contains("esc/enter")).unwrap();
    assert!(lines[y + 1].trim().is_empty());
    assert!(lines[y + 2].contains("Press ctrl+p"));
    assert!(lines[y + 3].contains("in any context."));
    assert!(lines[y + 4].trim().is_empty());
    assert!(lines[y + 5].contains("ok"));
}

#[test]
fn debug_dialog_footer_and_copy() {
    let mut a = app();
    let _ = render(&mut a, 100, 30);
    a.run_command("opencode.debug", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    // Large dialog at x=6: rows at the inset of 3, labels padded to 10 plus a gap.
    assert_eq!(col(row(&lines, "Debug"), "Debug"), 9);
    assert!(contains(&lines, "Version    2.0.26 (test)"), "{joined}");
    assert!(contains(&lines, "Session ID n/a"), "{joined}");
    assert!(
        contains(&lines, "Model      anthropic/claude-sonnet"),
        "{joined}"
    );
    let footer = row(&lines, "Share this when reporting an issue.");
    assert_eq!(col(footer, "Share"), 9);
    assert_eq!(
        col(footer, "copy enter") + "copy enter".len(),
        94 - 3,
        "{footer:?}"
    );
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("return"));
    assert!(
        clipboard().is_some_and(|t| t.starts_with("Version: 2.0.26 (test)\nDate: ")),
        "{:?}",
        clipboard()
    );
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Debug info copied to clipboard")
    );
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "✓ copied enter"), "{}", lines.join("\n"));
    assert_eq!(a.dialogs.len(), 1);
}

fn contains(lines: &[String], needle: &str) -> bool {
    lines.iter().any(|l| l.contains(needle))
}

#[test]
fn select_rows_and_footer_line_up_at_the_list_inset() {
    let mut a = app();
    a.run_command("opencode.settings", None);
    let lines = render(&mut a, 100, 30);
    // Title, rows and footer at x+4; the current marker takes the gutter at x+2.
    assert_eq!(col(row(&lines, "Settings"), "Settings"), 24);
    let theme = row(&lines, "Theme");
    assert_eq!(col(theme, "●"), 22, "{theme:?}");
    assert_eq!(col(theme, "Theme"), 24);
    // The upstream app fixture pins legacy captures to `opencode-classic`.
    assert_eq!(
        col(theme, "opencode-classic") + "opencode-classic".len(),
        76,
        "{theme:?}"
    );
    assert_eq!(col(row(&lines, "Color mode"), "Color mode"), 24);
    // Hints read label first, not bold.
    let hint = row(&lines, "change ←/→");
    assert_eq!(col(hint, "change"), 24);
    // Animations shows the setting's own default (off) and highlights has a row in Alerts.
    assert!(
        row(&lines, "Animations").ends_with("off"),
        "{}",
        lines.join("\n")
    );
    let keys: Vec<&str> = commands::settings().iter().map(|s| s.2).collect();
    let volume = keys.iter().position(|k| *k == "attention.volume").unwrap();
    assert_eq!(keys[volume + 1], "highlights");
}

#[test]
fn new_designs_select_marker_tracks_config() {
    let mut a = app();
    a.run_command("opencode.settings", None);
    let legacy = render(&mut a, 100, 30);
    assert!(row(&legacy, "Theme").contains('●'));

    let mut fresh = a.config.clone();
    fresh.set("experimental.new-designs", Some(json!(true)));
    a.apply_config(fresh);
    let redesigned = render(&mut a, 100, 30);
    assert!(row(&redesigned, "Theme").contains('▪'));

    let mut fresh = a.config.clone();
    fresh.set("experimental.new-designs", Some(json!(false)));
    a.apply_config(fresh);
    let legacy_again = render(&mut a, 100, 30);
    assert!(row(&legacy_again, "Theme").contains('●'));

    a.close_dialog();
    a.run_command("speed.list", None);
    if let Some(d) = a.dialogs.last_mut()
        && let Some(sel) = d.sel()
    {
        // Speed dialog exists only when the active model defines speeds; if open under legacy config, filter renders.
        assert!(sel.render_filter);
    }
}

#[test]
fn tab_no_longer_focuses_dialog_actions() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.list", None);
    let before = a.dialogs.last().cloned().unwrap();
    a.on_key(Stroke::key("tab"));
    let after = a.dialogs.last().cloned().unwrap();
    match (&before.body, &after.body) {
        (crate::ui::dialog::Body::Select(x), crate::ui::dialog::Body::Select(y)) => {
            assert_eq!(x.selected, y.selected)
        }
        _ => panic!("not a select"),
    }
    let lines = render(&mut a, 100, 30);
    assert!(
        contains(&lines, "delete ctrl+d  rename ctrl+r"),
        "{}",
        lines.join("\n")
    );
}

fn model(provider: &str, id: &str, name: &str, free: bool) -> ModelInfo {
    let mut v = json!({ "id": id, "providerID": provider, "name": name, "status": "active", "enabled": true });
    if free {
        v["cost"] = json!([{ "input": 0, "output": 0 }]);
    } else {
        v["cost"] = json!([{ "input": 3, "output": 15 }]);
    }
    serde_json::from_value(v).unwrap()
}

#[test]
fn models_open_on_the_current_model_in_server_order() {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.models = Some(vec![
        model("mock", "m1", "Mock One", false),
        model("opencode", "pickle", "Big Pickle", true),
        model("opencode", "zeta", "Zeta Free", true),
        model("opencode", "alpha", "Alpha", false),
    ]);
    // 2.4.1 (#65793): a listed provider with models beyond OpenCode's counts as connected, so only OpenCode is listed.
    loc.providers = Some(vec![ProviderInfo {
        id: "opencode".into(),
        name: "OpenCode".into(),
        ..Default::default()
    }]);
    a.default_model = Some(ModelRef {
        provider_id: "mock".into(),
        id: "m1".into(),
        variant: None,
    });
    a.run_command("model.list", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    // Nothing connected: no provider groups; free models first, otherwise the server's order.
    let order: Vec<usize> = ["Big Pickle", "Zeta Free", "Mock One", "Alpha"]
        .iter()
        .map(|n| lines.iter().position(|l| l.contains(n)).unwrap())
        .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{joined}");
    assert!(contains(&lines, "● Mock One"), "{joined}");
    // 2.2.7 (#62244): favorites work without a connection too.
    assert!(
        contains(&lines, "View all integrations ctrl+a  Favorite ctrl+f"),
        "{joined}"
    );
    let sel = a
        .dialogs
        .last_mut()
        .unwrap()
        .sel()
        .unwrap()
        .selected_value();
    assert_eq!(sel.as_deref(), Some("mock/m1"));
    // A connection groups by provider (opencode first) and offers favorites.
    a.close_dialog();
    a.store.location_mut("/work/proj").integrations = Some(vec![
        json!({ "id": "mock", "connections": [{ "id": "c1" }] }),
    ]);
    a.store.location_mut("/work/proj").providers = Some(vec![ProviderInfo {
        id: "mock".into(),
        name: "Mock".into(),
        ..Default::default()
    }]);
    a.run_command("model.list", None);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(
        contains(&lines, "Connect an integration ctrl+a  Favorite ctrl+f"),
        "{joined}"
    );
    let order: Vec<usize> = [
        "opencode",
        "Big Pickle",
        "Zeta Free",
        "Alpha",
        "Mock",
        "Mock One",
    ]
    .iter()
    .map(|n| {
        lines
            .iter()
            .position(|l| {
                inside(l)
                    .trim_start()
                    .trim_start_matches('●')
                    .trim_start()
                    .starts_with(n)
            })
            .unwrap_or_else(|| panic!("{n}: {joined}"))
    })
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{joined}");
}

#[test]
fn model_speeds_cycle_select_persist_and_stay_out_of_the_model_picker() {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.models = Some(vec![
        model("openai", "gpt", "GPT", false),
        serde_json::from_value(json!({
            "id":"gpt-slow","providerID":"openai","name":"GPT Slow","status":"active","enabled":true,
            "cost":[{"input":1.5,"output":0}],"experimental":{"speed":{"base":"gpt","id":"slow","faster":false}}
        })).unwrap(),
        serde_json::from_value(json!({
            "id":"gpt-fast","providerID":"openai","name":"GPT Fast","status":"active","enabled":true,
            "cost":[{"input":6,"output":0}],"experimental":{"speed":{"base":"gpt","id":"fast","faster":true}}
        })).unwrap(),
    ]);
    a.default_model = Some(ModelRef {
        provider_id: "openai".into(),
        id: "gpt".into(),
        variant: None,
    });

    let speeds = a.model_speeds();
    assert_eq!(
        speeds
            .iter()
            .map(|(speed, _)| speed.id.as_str())
            .collect::<Vec<_>>(),
        ["slow", "fast"]
    );
    assert_eq!(speeds[1].1, Some(2.0));
    let commands = a.commands();
    let speed = commands
        .iter()
        .find(|command| command.id == "speed.list")
        .unwrap();
    assert_eq!(speed.slash, Some("speed"));
    assert!(speed.aliases.contains(&"fast"));

    a.editor.text = "/speed".into();
    a.submit("steer");
    assert_eq!(
        a.dialogs.last().map(|dialog| dialog.purpose.as_str()),
        Some("speed")
    );
    let options: Vec<String> = a
        .dialogs
        .last_mut()
        .unwrap()
        .sel()
        .unwrap()
        .options
        .iter()
        .map(|option| option.value.clone())
        .collect();
    assert_eq!(options, ["slow", "standard", "fast"]);
    a.dialog_outcome(Outcome::Select("fast".into()));
    assert_eq!(a.current_model().unwrap().id, "gpt-fast");
    assert_eq!(a.current_model_speed().as_deref(), Some("fast"));
    assert_eq!(a.models.speed("openai/gpt").as_deref(), Some("fast"));
    let lines = render(&mut a, 100, 30);
    assert!(
        contains(&lines, "Fast"),
        "speed metadata missing:\n{}",
        lines.join("\n")
    );

    a.run_command("speed.cycle", None);
    assert_eq!(a.current_model().unwrap().id, "gpt-slow");
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_model().unwrap().id, "gpt");
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_model().unwrap().id, "gpt-fast");

    a.editor.text = "/fast".into();
    a.submit("steer");
    assert_eq!(
        a.dialogs.last().map(|dialog| dialog.purpose.as_str()),
        Some("speed")
    );
    a.close_dialog();

    a.run_command("model.list", None);
    let options: Vec<String> = a
        .dialogs
        .last_mut()
        .unwrap()
        .sel()
        .unwrap()
        .options
        .iter()
        .map(|option| option.value.clone())
        .collect();
    assert!(
        options
            .iter()
            .all(|option| !option.contains("gpt-fast") && !option.contains("gpt-slow"))
    );
    a.dialog_outcome(Outcome::Select("openai/gpt".into()));
    assert_eq!(
        a.current_model().unwrap().id,
        "gpt-fast",
        "the last speed is restored when the base model is chosen"
    );
}

#[test]
fn copy_copies_the_last_assistant_message() {
    let mut a = app();
    let sid = session(&mut a);
    let slash: Vec<String> = a
        .commands()
        .iter()
        .filter(|c| c.slash == Some("copy"))
        .map(|c| c.id.clone())
        .collect();
    assert_eq!(slash, vec!["messages.copy".to_string()]);
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.run_command("messages.copy", None);
    assert_eq!(
        clipboard().as_deref(),
        Some("I fixed the **bug**.\n\n- updated parser\n- added test")
    );
    let t = a.toast.clone().unwrap();
    assert_eq!(
        (t.variant.as_str(), t.message.as_str()),
        ("success", "Message copied to clipboard!")
    );
    // A later completed compaction with a summary wins.
    let msgs = a.store.messages.get_mut(&sid).unwrap();
    msgs.push(serde_json::from_value(json!({"id":"msg_4","type":"compaction","status":"completed","reason":"manual","summary":"  Summary text \n","time":{"created":80000}})).unwrap());
    a.toast = None;
    a.run_command("messages.copy", None);
    assert_eq!(clipboard().as_deref(), Some("Summary text"));
    // An assistant message without text parts.
    msgs_push(
        &mut a,
        &sid,
        json!({"id":"msg_5","type":"assistant","time":{"created":90000},"content":[{"type":"reasoning","text":"hmm","time":{"created":1}}]}),
    );
    a.toast = None;
    a.toast_queue.clear();
    a.run_command("messages.copy", None);
    let t = a.toast.clone().unwrap();
    assert_eq!(
        (t.variant.as_str(), t.message.as_str()),
        ("error", "No text content found in last assistant message")
    );
    // Multiple text parts join with a newline.
    let m: Message = serde_json::from_value(json!({"id":"msg_6","type":"assistant","time":{"created":1},"content":[{"type":"text","text":"a "},{"type":"text","text":" b"}]})).unwrap();
    assert_eq!(
        commands::last_assistant_text(&[m], None).as_deref(),
        Some("a \n b")
    );
    assert_eq!(commands::last_assistant_text(&[], None), None);
}

fn msgs_push(a: &mut App, sid: &str, v: serde_json::Value) {
    a.store
        .messages
        .get_mut(sid)
        .unwrap()
        .push(serde_json::from_value(v).unwrap());
}

#[test]
fn session_sharing_is_gone() {
    let mut a = app();
    session(&mut a);
    assert!(
        !a.commands()
            .iter()
            .any(|c| c.id == "session.share" || c.slash == Some("share"))
    );
    let desc = crate::keymap::defs::DEFINITIONS
        .iter()
        .find(|d| d.0 == "session.share")
        .map(|d| d.2);
    assert_eq!(desc, Some("Deprecated: session sharing was removed"));
    a.on_key(Stroke::ctrl("p"));
    let lines = render(&mut a, 100, 60);
    assert!(!contains(&lines, "Share session"), "{}", lines.join("\n"));
}

#[test]
fn slash_menu_opens_only_at_the_start() {
    let mut a = app();
    for c in "hi /mod".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert!(a.autocomplete.is_none());
    let mut a = app();
    a.on_key(Stroke::key("/"));
    assert_eq!(
        a.autocomplete.as_ref().map(|x| x.mode.as_str()),
        Some("command")
    );
}

#[test]
fn locale_number_never_shows_1000k() {
    assert_eq!(crate::util::locale::number(999_949.0), "999.9K");
    assert_eq!(crate::util::locale::number(999_950.0), "1.0M");
}

#[test]
fn export_options_legacy_layout() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.export", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let y = lines
        .iter()
        .position(|l| l.contains("Export session"))
        .unwrap();
    assert_eq!(col(&lines[y], "Export session"), 23);
    assert_eq!(
        col(&lines[y + 2], "Export as:  ◉ Markdown   ○ JSON"),
        23,
        "{joined}"
    );
    assert!(lines[y + 4].contains("[x] Include thinking"), "{joined}");
    assert!(inside(&lines[y + 5]).trim().is_empty(), "{joined}");
    assert!(lines[y + 6].contains("[x] Include tools"), "{joined}");
    let buttons = &lines[y + 8];
    assert_eq!(col(buttons, "Copy") - 4, 77 - 12 - 1 - 14, "{buttons:?}");
    assert!(buttons.ends_with("Export"), "{buttons:?}");
}

#[test]
fn btw_answer_header_and_footer() {
    let mut a = app();
    let _ = render(&mut a, 100, 30);
    let d = commands::btw_answer(&a, "what  is\nthis?", "It is **fine**.", false);
    a.open_dialog(d);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let head = row(&lines, "/btw");
    assert_eq!(col(head, "/btw"), 9);
    assert_eq!(col(head, "what is this?"), 15, "{joined}");
    assert_eq!(col(head, "esc") + 3, 91);
    assert!(contains(&lines, "copy c  scroll j/k ↑/↓"), "{joined}");
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("c"));
    assert_eq!(clipboard().as_deref(), Some("It is **fine**."));
    let lines = render(&mut a, 100, 30);
    assert!(
        contains(&lines, "✓ copied  scroll j/k ↑/↓"),
        "{}",
        lines.join("\n")
    );
}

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
