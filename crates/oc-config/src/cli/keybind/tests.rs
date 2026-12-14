//! Tests for the keybind table, override decoding and `parse`.

use super::*;
use serde_json::json;

#[test]
fn table_shape() {
    assert_eq!(DEFINITIONS.len(), 247);
    assert_eq!(DEFINITIONS[0].name, "leader");
    assert_eq!(default_value("leader"), Some(json!("ctrl+x")));
    assert_eq!(default_value("input.undo"), Some(json!("ctrl+-,super+z")));
    assert_eq!(
        default_value("prompt.paste"),
        Some(json!({"key": "ctrl+v", "preventDefault": false}))
    );
    assert_eq!(
        default_value("session.media.view"),
        Some(json!("<leader>i"))
    );
    assert_eq!(default_value("media.pip.toggle"), Some(json!("<leader>p")));
    assert_eq!(default_value("media.pip.expand"), Some(json!("<leader>o")));
    assert_eq!(default_value("media.pip.close"), Some(json!("none")));
    assert_eq!(
        description("which-key.end"),
        Some("Jump to last which-key binding")
    );
    assert!(is_definition("terminal.suspend"));
    assert!(!is_definition("app.heap_snapshot"));
    let mut names: Vec<_> = DEFINITIONS.iter().map(|d| d.name).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), DEFINITIONS.len());
}

#[test]
fn decode_accepts_binding_forms_and_strips_unknown() {
    let decoded = decode_overrides(&json!({
        "session.new": "ctrl+n",
        "bogus.key": "x",
        "app.exit": false,
        "leader": ["ctrl+a", {"name": "b", "ctrl": true, "extra": 1}, {"key": {"name": "c"}, "event": "release", "custom": [1]}],
    }))
    .unwrap();
    // definition order, not input order
    assert_eq!(
        decoded.keys().collect::<Vec<_>>(),
        vec!["leader", "app.exit", "session.new"]
    );
    assert_eq!(
        decoded["leader"],
        json!(["ctrl+a", {"name": "b", "ctrl": true}, {"key": {"name": "c"}, "event": "release", "custom": [1]}])
    );
    assert_eq!(decoded["app.exit"], json!(false));
}

#[test]
fn decode_rejects_invalid_known_values() {
    assert!(decode_overrides(&json!({"app.exit": true})).is_none());
    assert!(decode_overrides(&json!({"app.exit": 1})).is_none());
    assert!(decode_overrides(&json!({"app.exit": null})).is_none());
    assert!(decode_overrides(&json!({"app.exit": {"key": "a", "event": "hold"}})).is_none());
    assert!(decode_overrides(&json!({"app.exit": {"name": "a", "ctrl": "yes"}})).is_none());
    assert!(decode_overrides(&json!({"app.exit": [false]})).is_none());
    assert!(decode_overrides(&json!(["x"])).is_none());
    // invalid unknown keys are irrelevant
    assert!(decode_overrides(&json!({"nope": 5})).unwrap().is_empty());
}

#[test]
fn keystroke_wins_over_binding_object() {
    assert_eq!(
        decode_binding_item(&json!({"name": "a", "key": "b"})),
        Some(json!({"name": "a"}))
    );
}

#[test]
fn parse_errors_and_defaults() {
    let mut one = IndexMap::new();
    one.insert("nope".to_string(), json!("x"));
    assert_eq!(parse(&one).unwrap_err(), "Unrecognized keybind: nope");
    one.insert("also.nope".to_string(), json!("y"));
    assert_eq!(
        parse(&one).unwrap_err(),
        "Unrecognized keybinds: nope, also.nope"
    );

    let mut ok = IndexMap::new();
    ok.insert("app.exit".to_string(), json!("ctrl+q"));
    let parsed = parse(&ok).unwrap();
    assert_eq!(parsed.len(), DEFINITIONS.len());
    assert_eq!(parsed["app.exit"], json!("ctrl+q"));
    assert_eq!(parsed["leader"], json!("ctrl+x"));
}
