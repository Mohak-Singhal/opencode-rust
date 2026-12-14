//! Unit tests for `v1_import`.

use super::js::{decode_uri_component, node_base64_decode};
use super::migrate::{legacy_tool_notice, migrate_error, normalize_finish};
use super::*;
use std::collections::HashSet;

/// `v1-migration.test.ts`: the legacy tool notice, `todowrite` among the removed tools.
#[test]
fn legacy_tool_notice_lists_todowrite_as_removed() {
    let row = |r#type: &str, data: Value| MessageRow {
        id: "msg_1".into(),
        session_id: "ses_test".into(),
        r#type: r#type.into(),
        seq: 0,
        time_created: 1,
        time_updated: 1,
        data,
    };
    let calls: Vec<Value> = ["bash", "read", "glob", "todowrite", "task", "apply_patch"]
        .iter()
        .map(|name| serde_json::json!({ "type": "tool", "id": name, "name": name }))
        .collect();
    let notice = legacy_tool_notice(&[
        row("user", serde_json::json!({})),
        row("assistant", serde_json::json!({ "content": calls })),
    ]);
    assert_eq!(
        notice.as_deref(),
        Some(
            [
                "The available tools have changed.",
                "The following tools were renamed and must be called by their new names: `bash` is now `shell`; `task` is now `subagent`; `apply_patch` is now `patch`.",
                "The `subagent` tool takes `agent` instead of `subagent_type` and `sessionID` instead of `task_id`.",
                "The `read` tool now takes `path` instead of `filePath`.",
                "The `todowrite` tool is no longer available by default. Only call it if it is in your tool list.",
            ]
            .join("\n\n")
            .as_str()
        )
    );
    let todo = [row(
        "assistant",
        serde_json::json!({ "content": [{ "type": "tool", "id": "t", "name": "todowrite" }] }),
    )];
    assert_eq!(
        legacy_tool_notice(&todo).as_deref(),
        Some(
            "The available tools have changed.\n\nThe `todowrite` tool is no longer available by default. Only call it if it is in your tool list."
        )
    );
}

#[test]
fn js_numbers() {
    let n = |s: &str| js_number(&serde_json::from_str::<serde_json::Number>(s).unwrap());
    assert_eq!(n("0.00020555"), "0.00020555");
    assert_eq!(n("1.0"), "1");
    assert_eq!(n("-0"), "0");
    assert_eq!(n("1e-7"), "1e-7");
    assert_eq!(n("1.5e-7"), "1.5e-7");
    assert_eq!(n("0.000001"), "0.000001");
    assert_eq!(n("1e21"), "1e+21");
    assert_eq!(n("123456789012345678901"), "123456789012345680000");
    assert_eq!(n("9007199254740993"), "9007199254740992");
    assert_eq!(n("12.5"), "12.5");
    assert_eq!(n("-3.25e30"), "-3.25e+30");
}

#[test]
fn js_key_order() {
    let v: Value = serde_json::from_str(
        r#"{"b":1,"10":2,"a":{"2":true,"1":null,"x":"\u0001"},"01":3,"4294967295":4,"0":5}"#,
    )
    .unwrap();
    assert_eq!(
        js_stringify(&v),
        r#"{"0":5,"10":2,"b":1,"a":{"1":null,"2":true,"x":"\u0001"},"01":3,"4294967295":4}"#
    );
}

#[test]
fn synthetic_ids_are_salted() {
    let mut used = HashSet::new();
    let a = synthetic_id("msg_13271bf900019zAFj6LFkgRxuo", &mut used);
    assert!(a.starts_with("msg_13271bf90001"));
    assert_eq!(a.len(), 30);
    let mut again = HashSet::new();
    assert_eq!(
        synthetic_id("msg_13271bf900019zAFj6LFkgRxuo", &mut again),
        a
    );
    let b = synthetic_id("msg_13271bf900019zAFj6LFkgRxuo", &mut used);
    assert_ne!(a, b);
}

#[test]
fn data_urls() {
    assert_eq!(node_base64_decode("aGk"), b"hi");
    assert_eq!(node_base64_decode("aG k=\n"), b"hi");
    assert_eq!(decode_uri_component("a%20b%C3%A9").unwrap(), "a bé");
    assert!(decode_uri_component("%E0%A4%A").is_err());
    assert!(decode_uri_component("%C3").is_err());
}

#[test]
fn finish_and_errors() {
    assert_eq!(normalize_finish(Some("tool-calls")), Some("tool-calls"));
    assert_eq!(normalize_finish(Some("other")), Some("unknown"));
    assert_eq!(normalize_finish(Some("")), None);
    let e: Map<String, Value> =
        serde_json::from_str(r#"{"name":"MessageOutputLengthError","data":{}}"#).unwrap();
    assert_eq!(
        migrate_error(&e),
        json!({"type":"provider.invalid-output","message":"The model exceeded its output limit"})
    );
}

#[test]
fn root_of_data_dir() {
    assert_eq!(path_root(Path::new("/home/x/.local/share/opencode")), "/");
    assert_eq!(path_root(Path::new("relative/dir")), "");
    if cfg!(windows) {
        assert_eq!(
            path_root(Path::new(r"C:\Users\x\.local\share\opencode")),
            r"C:\"
        );
        assert_eq!(path_root(Path::new("C:/Users/x")), "C:/");
    }
}
