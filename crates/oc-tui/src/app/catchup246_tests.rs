//! OpenCode v2.4.6 TUI catch-up: `prompt.hints` controls the agent and command shortcut hints.

use super::tests::{app, render};
use crate::keymap::Stroke;
use serde_json::json;

#[test]
fn prompt_shortcut_hints_are_visible_by_default_and_can_be_hidden() {
    let mut a = app();
    let default = render(&mut a, 100, 40).join("\n");
    assert!(default.contains("agents"), "{default}");
    assert!(default.contains("commands"), "{default}");

    let setting = super::commands::settings()
        .into_iter()
        .find(|entry| entry.2 == "prompt.hints")
        .expect("Shortcut hints setting is registered");
    assert_eq!(setting.0, "Input");
    assert_eq!(setting.1, "Shortcut hints");
    assert_eq!(setting.3, vec![json!(false), json!(true)]);
    assert_eq!(setting.5, json!(true));

    // The settings action uses the same left/right cycle as other boolean settings.
    a.change_setting("prompt.hints", -1);
    assert_eq!(a.config.get("prompt.hints"), Some(&json!(false)));
    a.close_dialog();
    let hidden = render(&mut a, 100, 40).join("\n");
    assert!(!hidden.contains("agents"), "{hidden}");
    assert!(!hidden.contains("commands"), "{hidden}");

    a.change_setting("prompt.hints", 1);
    assert_eq!(a.config.get("prompt.hints"), Some(&json!(true)));
    a.close_dialog();
    let restored = render(&mut a, 100, 40).join("\n");
    assert!(restored.contains("agents"), "{restored}");
    assert!(restored.contains("commands"), "{restored}");
}

#[test]
fn slash_autocomplete_lists_a_command_once_and_shows_a_matched_alias() {
    let mut a = app();
    a.on_key(Stroke::key("/"));
    let items = &a.autocomplete.as_ref().expect("slash autocomplete").items;
    let connect: Vec<_> = items
        .iter()
        .filter(|item| item.value == "provider.connect")
        .collect();
    assert_eq!(connect.len(), 1, "{items:?}");
    assert_eq!(connect[0].display.trim(), "/connect");

    let mut alias = app();
    alias.on_key(Stroke::key("/"));
    for ch in "log".chars() {
        alias.on_key(Stroke::key(&ch.to_string()));
    }
    let items = &alias
        .autocomplete
        .as_ref()
        .expect("filtered slash autocomplete")
        .items;
    let connect = items
        .iter()
        .find(|item| item.value == "provider.connect")
        .expect("login alias match");
    assert_eq!(connect.display.trim(), "/login");
    assert_eq!(connect.data["name"], "login");
}
