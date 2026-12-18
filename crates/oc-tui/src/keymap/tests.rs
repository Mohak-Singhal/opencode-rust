use super::*;

#[test]
fn parse_basic() {
    let s = parse_sequence("ctrl+x").unwrap();
    assert_eq!(s, vec![Stroke::ctrl("x")]);
    let s = parse_sequence("<leader>n").unwrap();
    assert!(s[0].leader);
    assert_eq!(s[1].name, "n");
    let s = parse_sequence("gg").unwrap();
    assert_eq!(s.len(), 2);
    let s = parse_sequence("<leader>return").unwrap();
    assert_eq!(s[1].name, "return");
    let s = parse_sequence("pgup").unwrap();
    assert_eq!(s[0].name, "pageup");
    let s = parse_sequence("enter").unwrap();
    assert_eq!(s[0].name, "return");
    let s = parse_sequence("alt+shift+down").unwrap();
    assert!(s[0].meta && s[0].shift && s[0].name == "down");
    let s = parse_sequence("ctrl+-").unwrap();
    assert_eq!(s[0].name, "-");
    let s = parse_sequence("shift+?").unwrap();
    assert_eq!(s[0].name, "?");
    let s = parse_sequence("f2").unwrap();
    assert_eq!(s[0].name, "f2");
    let s = parse_sequence("ctrl+alt+[").unwrap();
    assert!(s[0].ctrl && s[0].meta && s[0].name == "[");
    let s = parse_sequence("shift+g").unwrap();
    assert!(s[0].shift && s[0].name == "g");
    assert!(parse_bindings("a,,b").is_err());
    assert!(parse_sequence("<foo>").is_err());
}

#[test]
fn format() {
    let kb = Keybinds::new(None, 2000, true);
    assert_eq!(kb.shortcut("session.new"), "ctrl+x n");
    assert_eq!(kb.shortcut("app.exit"), "ctrl+c");
    assert_eq!(kb.shortcut_all("session.tab.next"), "ctrl+tab, alt+↓");
    assert_eq!(kb.shortcut("prompt.queue"), "ctrl+x enter");
    assert_eq!(kb.shortcut("session.page.up"), "pgup");
    assert_eq!(kb.shortcut("agent.cycle"), "shift+tab");
    assert_eq!(kb.shortcut("command.palette.show"), "ctrl+p");
    assert_eq!(
        kb.shortcut_all("command.palette.show"),
        "ctrl+p, ctrl+shift+p, super+k"
    );
    assert_eq!(kb.shortcut("session.message.user.next"), "alt+super+]");
    assert_eq!(kb.shortcut("session.message.user.previous"), "alt+super+[");
    assert_eq!(kb.shortcut("session.tab.next_unread"), "shift+alt+↓");
    assert_eq!(kb.shortcut("theme.switch"), "");
    assert_eq!(kb.shortcut("diff.first"), "g g");
}

#[test]
fn overrides_and_platform() {
    let over = serde_json::json!({"session.new": "none", "leader": "ctrl+a", "model.list": ["<leader>m", "f9"]});
    let kb = Keybinds::new(Some(&over), 2000, false);
    assert_eq!(kb.get("session.new").len(), 0);
    assert_eq!(kb.shortcut_all("model.list"), "ctrl+a m, f9");
    assert_eq!(kb.get("terminal.suspend").len(), 0);
    assert_eq!(kb.shortcut_all("input.undo"), "ctrl+z, ctrl+-, super+z");
}

#[test]
fn matching() {
    let kb = Keybinds::new(None, 2000, true);
    let leader = Stroke::ctrl("x");
    assert_eq!(
        kb.match_command("session.new", std::slice::from_ref(&leader)),
        Match::Prefix
    );
    assert_eq!(
        kb.match_command("session.new", &[leader, Stroke::key("n")]),
        Match::Full
    );
    let ev = stroke_from_event(&KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT)).unwrap();
    assert_eq!(kb.match_command("diff.help", &[ev]), Match::Full);
    let ev = stroke_from_event(&KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT)).unwrap();
    assert_eq!(kb.match_command("diff.last", &[ev]), Match::Full);
    assert_eq!(kb.shortcut("speed.cycle"), "");
    assert_eq!(kb.shortcut("speed.list"), "");
    assert_eq!(defs::DEFINITIONS.len(), 255);
}
