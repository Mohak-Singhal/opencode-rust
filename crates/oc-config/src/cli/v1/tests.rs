//! Tests for the v1 tables and the `TuiConfigV1.Info` decode.

use super::*;
use serde_json::json;

#[test]
fn tables() {
    assert_eq!(V1_DEFINITIONS.len(), 183);
    assert_eq!(COMMAND_MAP.len(), 162);
    assert_eq!(command_map("app_exit"), Some("app.exit"));
    assert_eq!(command_map("command_list"), Some("command.palette.show"));
    assert_eq!(command_map("editor_open"), Some("prompt.editor"));
    assert_eq!(command_map("theme_list"), Some("theme.switch"));
    assert_eq!(
        command_map("sidebar_toggle"),
        Some("session.sidebar.toggle")
    );
    assert_eq!(command_map("status_view"), Some("opencode.status"));
    assert_eq!(command_map("messages_page_up"), Some("session.page.up"));
    assert_eq!(command_map("messages_undo"), Some("session.undo"));
    assert_eq!(
        command_map("display_thinking"),
        Some("session.toggle.thinking")
    );
    assert_eq!(command_map("input_clear"), Some("prompt.clear"));
    assert_eq!(command_map("input_paste"), Some("prompt.paste"));
    assert_eq!(
        command_map("history_previous"),
        Some("prompt.history.previous")
    );
    assert_eq!(
        command_map("model_provider_list"),
        Some("model.dialog.provider")
    );
    assert_eq!(
        command_map("model_favorite_toggle"),
        Some("model.dialog.favorite")
    );
    assert_eq!(command_map("app_heap_snapshot"), Some("app.heap_snapshot"));
    assert!(!super::super::keybind::is_definition("app.heap_snapshot"));
    assert_eq!(command_map("leader"), None);
    // `leader` stays `leader` via the Definitions fallback in migration.
    assert!(super::super::keybind::is_definition("leader"));
    assert!(is_legacy_target("app.heap_snapshot"));
    assert_eq!(legacy_targets().len(), 162);
    // every mapped target except app.heap_snapshot is a v2 definition
    let missing: Vec<_> = COMMAND_MAP
        .iter()
        .filter(|(_, to)| !super::super::keybind::is_definition(to))
        .map(|(_, to)| *to)
        .collect();
    assert_eq!(missing, vec!["app.heap_snapshot"]);
}

#[test]
fn decodes_full_v1_config() {
    let decoded = decode_tui_v1(&json!({
        "$schema": "https://opencode.ai/tui.json",
        "theme": "tokyonight",
        "keybinds": {"app_exit": "ctrl+q", "unknown_thing": "x", "leader": "ctrl+a"},
        "plugin": ["a", ["b", {"x": 1}]],
        "plugin_enabled": {"a": true, "c": false},
        "leader_timeout": 1500,
        "attention": {"sound": false, "enabled": true, "sounds": {"error": "/e.wav", "zzz": "q"}},
        "prompt": {"max_width": "auto"},
        "scroll_speed": 2.5,
        "scroll_acceleration": {"enabled": true},
        "diff_style": "stacked",
        "mouse": false,
        "cursor": {"blinking": false, "style": "line", "x": 1},
        "extra": {"ignored": true}
    }))
    .unwrap();
    assert_eq!(decoded.theme.as_deref(), Some("tokyonight"));
    let keybinds = decoded.keybinds.unwrap();
    assert_eq!(
        keybinds.keys().collect::<Vec<_>>(),
        vec!["leader", "app_exit"]
    );
    assert_eq!(
        decoded.plugin.unwrap(),
        vec![
            PluginSpec::Name("a".into()),
            PluginSpec::Tuple("b".into(), json!({"x": 1}).as_object().unwrap().clone())
        ]
    );
    assert_eq!(decoded.plugin_enabled.unwrap().get("c"), Some(&false));
    assert_eq!(decoded.leader_timeout, Some(Number::from(1500)));
    let attention = decoded.attention.unwrap();
    assert_eq!(
        attention.keys().collect::<Vec<_>>(),
        vec!["enabled", "sound", "sounds"]
    );
    assert_eq!(attention["sounds"], json!({"error": "/e.wav"}));
    assert_eq!(
        decoded.scroll_acceleration,
        Some(ScrollAcceleration { enabled: true })
    );
    assert_eq!(decoded.diff_style.as_deref(), Some("stacked"));
    assert_eq!(decoded.mouse, Some(false));
    assert_eq!(
        decoded.cursor,
        Some(json!({"style": "line", "blinking": false}))
    );
}

#[test]
fn rejects_invalid_declared_fields() {
    assert!(decode_tui_v1(&json!([])).is_none());
    assert!(decode_tui_v1(&json!({"theme": 1})).is_none());
    assert!(decode_tui_v1(&json!({"leader_timeout": 0})).is_none());
    assert!(decode_tui_v1(&json!({"leader_timeout": 1.5})).is_none());
    assert!(decode_tui_v1(&json!({"scroll_speed": 0})).is_none());
    assert!(decode_tui_v1(&json!({"attention": {"volume": 2}})).is_none());
    assert!(decode_tui_v1(&json!({"attention": {"sounds": {"error": 1}}})).is_none());
    assert!(decode_tui_v1(&json!({"diff_style": "split"})).is_none());
    assert!(decode_tui_v1(&json!({"plugin": [["a"]]})).is_none());
    assert!(decode_tui_v1(&json!({"plugin": [["a", {}, 1]]})).is_none());
    assert!(decode_tui_v1(&json!({"scroll_acceleration": {}})).is_none());
    assert!(decode_tui_v1(&json!({"keybinds": {"app_exit": true}})).is_none());
    assert!(decode_tui_v1(&json!({"cursor": {"style": "bar"}})).is_none());
    assert!(decode_tui_v1(&json!({"prompt": {"max_width": "wide"}})).is_none());
    assert!(decode_tui_v1(&json!({"mouse": null})).is_none());
    // unknown fields are ignored
    assert!(decode_tui_v1(&json!({"whatever": null})).is_some());
}

#[test]
fn integral_floats_normalize() {
    let decoded = decode_tui_v1(&json!({"leader_timeout": 2000.0, "scroll_speed": 1.0})).unwrap();
    assert_eq!(
        serde_json::to_string(&decoded.leader_timeout).unwrap(),
        "2000"
    );
    assert_eq!(serde_json::to_string(&decoded.scroll_speed).unwrap(), "1");
}
