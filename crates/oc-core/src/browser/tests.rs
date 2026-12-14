//! Unit tests for `browser`.

use super::*;

fn issue(method: &str, input: Value) -> Option<String> {
    input_issue(input_schema(method).unwrap(), &input)
}

#[test]
fn rpc_inputs_fail_like_effect() {
    let tab = "tab_00000000-0000-4000-8000-000000000001";
    assert_eq!(
        issue(
            "attach",
            json!({"sessionID": "ses_1", "connectionID": "c", "version": 3})
        )
        .unwrap(),
        "Expected 4\n  at [\"version\"]"
    );
    assert_eq!(
        issue(
            "attach",
            json!({"sessionID": "nope", "connectionID": "c", "version": 4})
        )
        .unwrap(),
        "Expected a string starting with \"ses\"\n  at [\"sessionID\"]"
    );
    assert_eq!(
        issue(
            "attach",
            json!({"sessionID": 1, "connectionID": "c", "version": 4})
        )
        .unwrap(),
        "Expected Session.ID\n  at [\"sessionID\"]"
    );
    assert_eq!(
        issue("attach", json!({})).unwrap(),
        "Missing key\n  at [\"sessionID\"]"
    );
    assert_eq!(issue("attach", Value::Null).unwrap(), "Expected object");
    assert_eq!(
        issue("state", json!({"sessionID": "ses_1", "connectionID": "c", "state": {"tabs": [{"id": "nope"}], "focusedTabID": null}}))
            .unwrap(),
        "Expected a string matching the RegExp ^tab_[a-f0-9-]{36}$\n  at [\"state\"][\"tabs\"][0][\"id\"]"
    );
    assert_eq!(
        issue("tunnel.open", json!({"sessionID": "ses_1", "connectionID": "c", "target": {"host": "127.0.0.1", "port": 0}})).unwrap(),
        "Expected a value between 1 and 65535\n  at [\"target\"][\"port\"]"
    );
    assert_eq!(
        issue("tunnel.open", json!({"sessionID": "ses_1", "connectionID": "c", "target": {"host": "a b", "port": 80}})).unwrap(),
        "Expected a string matching the RegExp ^[a-zA-Z0-9._:%-]+$\n  at [\"target\"][\"host\"]"
    );
    let state = json!({"tabs": [{"id": tab, "url": "about:blank", "title": "", "loading": false, "canGoBack": false, "canGoForward": false, "generation": 0}], "focusedTabID": tab});
    assert_eq!(
        issue(
            "state",
            json!({"sessionID": "ses_1", "connectionID": "c", "state": state})
        ),
        None
    );
}

#[test]
fn tunnel_capability_is_advertised_only_when_enabled() {
    let attached = json!({"type":"attached", "connectionID":"c", "version":4});
    assert_eq!(
        control_for_features(attached.clone(), true)["capabilities"],
        json!(["tunnel.ws.v1"]),
    );
    assert!(
        control_for_features(attached.clone(), false)
            .get("capabilities")
            .is_none()
    );
    let other = json!({"type":"closed"});
    assert!(
        control_for_features(other, true)
            .get("capabilities")
            .is_none()
    );
}

#[test]
fn commands_put_the_type_first_and_send_upload_names() {
    let action = json!({"tabID": "tab_x", "ref": "e1", "paths": ["dir/a.txt"], "type": "files.upload", "extra": 1});
    let tab = json!({"generation": 3});
    let upload = files::File {
        id: "file_1".into(),
        name: "a.txt".into(),
        mime: "text/plain".into(),
        data: b"hi".to_vec(),
    };
    let command = encode_command(&action, Some(&tab), &[upload]);
    assert_eq!(
        serde_json::to_string(&command).unwrap(),
        r#"{"action":{"type":"files.upload","tabID":"tab_x","ref":"e1","paths":["a.txt"]},"generation":3,"files":[{"id":"file_1","name":"a.txt","mime":"text/plain","data":"aGk="}]}"#
    );
    assert_eq!(
        serde_json::to_string(&encode_command(&json!({"type": "tabs.list"}), None, &[])).unwrap(),
        r#"{"action":{"type":"tabs.list"},"files":[]}"#
    );
}
