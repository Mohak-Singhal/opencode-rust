//! Unit tests for `validate`.

use super::*;
use serde_json::json;

fn msg(op: &str, body: Value) -> Option<String> {
    payload_issue(op, &body)
}

// Expected strings are the upstream server's actual responses (scripts/parity errors_validation).
#[test]
fn upstream_messages() {
    assert_eq!(
        msg("session.prompt", json!({})).unwrap(),
        "Missing key\n  at [\"text\"]"
    );
    assert_eq!(
        msg("session.prompt", json!({"text": 5})).unwrap(),
        "Expected string\n  at [\"text\"]"
    );
    assert_eq!(
        msg("session.prompt", json!({"text": null})).unwrap(),
        "Expected string\n  at [\"text\"]"
    );
    assert_eq!(
        msg("session.prompt", json!({"text": "x", "delivery": "later"})).unwrap(),
        "Expected Session.Inbox.Delivery\n  at [\"delivery\"]"
    );
    assert_eq!(
        msg(
            "session.prompt",
            json!({"text": "x", "files": [{"uri": 5}]})
        )
        .unwrap(),
        "Expected string\n  at [\"files\"][0][\"uri\"]"
    );
    assert_eq!(msg("session.prompt", json!([])).unwrap(), "Expected object");
    assert_eq!(
        msg("session.prompt", json!({"text": "x", "id": "nope"})).unwrap(),
        "Expected a string starting with \"msg_\"\n  at [\"id\"]"
    );
    assert_eq!(
        msg("session.create", json!({"parentID": "nope"})).unwrap(),
        "Expected a string starting with \"ses\"\n  at [\"parentID\"]"
    );
    assert_eq!(
        msg("session.create", json!({"title": 1})).unwrap(),
        "Expected string | null\n  at [\"title\"]"
    );
    assert_eq!(
        msg("session.create", json!({"model": {"id": "m1"}})).unwrap(),
        "Missing key\n  at [\"model\"][\"providerID\"]"
    );
    assert_eq!(
        msg("session.permission.reply", json!({"decision": "maybe"})).unwrap(),
        "Expected Permission.Reply\n  at [\"decision\"]"
    );
    assert_eq!(
        msg("session.fork", json!({"before": 3})).unwrap(),
        "Expected Session.Message.ID | null\n  at [\"before\"]"
    );
    assert_eq!(
        msg("session.switchModel", json!({"model": "mock/m1"})).unwrap(),
        "Expected Model.Ref\n  at [\"model\"]"
    );
    assert_eq!(
        msg(
            "session.form.create",
            json!({"title": "t", "fields": [{"key": "x", "type": "nope"}]})
        )
        .unwrap(),
        "Expected Form.Field\n  at [\"fields\"][0]"
    );
    assert_eq!(
        msg("credential.create", json!({"x": 1})).unwrap(),
        "Missing key\n  at [\"integrationID\"]"
    );
    assert_eq!(
        msg(
            "session.form.create",
            json!({"title": "Empty", "fields": []})
        )
        .unwrap(),
        "Missing key\n  at [\"fields\"][0]"
    );
}

// Automation targets: a `session` or a `subagent`, the other member's key `Never`; triggers and actions by their
// `type` (strings captured from the 2.3.1 server).
#[test]
fn automation_create_members() {
    let op = "experimental.automation.create";
    let body = |action: Value| json!({"name": "n", "trigger": {"type": "every", "every": "1 hour"}, "action": action});
    assert_eq!(
        msg(op, body(json!({"type": "prompt", "prompt": "p"}))),
        None
    );
    assert_eq!(
        msg(
            op,
            body(json!({"type": "prompt", "prompt": "p", "to": {"subagent": "general"}}))
        ),
        None
    );
    assert_eq!(
        msg(
            op,
            body(json!({"type": "code", "code": "return 1", "args": {"a": 1}}))
        ),
        None
    );
    assert_eq!(
        msg(op, body(json!({"type": "prompt", "prompt": "p", "to": {"session": "ses_x", "subagent": "a"}}))).unwrap(),
        "Expected never\n  at [\"action\"][\"to\"][\"subagent\"]\nExpected never\n  at [\"action\"][\"to\"][\"session\"]"
    );
    assert_eq!(
        msg(op, body(json!({"type": "code", "code": ""}))).unwrap(),
        "Expected a value with a length of at least 1\n  at [\"action\"][\"code\"]"
    );
    assert_eq!(
        msg(op, json!({"name": "n", "trigger": {"every": "1h"}, "action": {"type": "prompt", "prompt": "p"}})).unwrap(),
        "Expected Automation.Trigger\n  at [\"trigger\"]"
    );
    assert_eq!(
        msg(op, json!({"trigger": {}, "action": {}})).unwrap(),
        "Missing key\n  at [\"name\"]"
    );
    assert_eq!(
        msg(
            "experimental.generate.video.create",
            json!({"model": "x/y", "prompt": "p"})
        )
        .unwrap(),
        "Expected Model.Ref\n  at [\"model\"]"
    );
}

#[test]
fn valid_bodies_pass() {
    assert_eq!(
        msg(
            "session.prompt",
            json!({"text": "hi", "delivery": "queue", "resume": false})
        ),
        None
    );
    assert_eq!(
        msg(
            "session.create",
            json!({"title": null, "location": {"directory": "/tmp"}})
        ),
        None
    );
    assert_eq!(
        msg(
            "session.form.create",
            json!({"title": "t", "fields": [{"key": "x", "type": "string"}, {"key": "n", "type": "integer", "minimum": 1}]})
        ),
        None
    );
    assert_eq!(
        msg("session.update", json!({"title": "ok", "bogus": 1})),
        None
    );
}

// The `experimental.browser` RPC's `result` input; expected strings are upstream's answers.
#[test]
fn plugin_rpc_inputs() {
    let schema = json!({
        "type": "object",
        "properties": {"sessionID": {"$ref": "#/$defs/Session.ID"}, "outcome": {"$ref": "#/$defs/Test.Outcome"}},
        "required": ["sessionID", "outcome"],
        "$defs": {
            "Session.ID": {"type": "string", "pattern": "^ses"},
            "Test.FileID": {"type": "string", "pattern": "^file_[a-f0-9-]{36}$"},
            "Test.Outcome": {"anyOf": [
                {"type": "object", "properties": {"type": {"type": "string", "enum": ["success"]}, "result": {"type": "object", "properties": {"files": {"type": "array", "items": {"type": "object", "properties": {"id": {"$ref": "#/$defs/Test.FileID"}}, "required": ["id"]}}}, "required": ["files"]}}, "required": ["type", "result"]},
                {"type": "object", "properties": {"type": {"type": "string", "enum": ["failure"]}, "code": {"type": "string"}}, "required": ["type", "code"]}
            ]}
        }
    });
    let issue = |v: Value| schema_issue(&schema, &v);
    assert_eq!(
        issue(json!({"sessionID": 1, "outcome": {}})).unwrap(),
        "Expected Session.ID\n  at [\"sessionID\"]"
    );
    assert_eq!(
        issue(json!({"sessionID": "x", "outcome": {}})).unwrap(),
        "Expected a string starting with \"ses\"\n  at [\"sessionID\"]"
    );
    assert_eq!(
        issue(json!({"sessionID": "ses", "outcome": {"type": "nope"}})).unwrap(),
        "Expected Test.Outcome\n  at [\"outcome\"]"
    );
    assert_eq!(
        issue(json!({"sessionID": "ses", "outcome": {"type": "failure"}})).unwrap(),
        "Missing key\n  at [\"outcome\"][\"code\"]"
    );
    assert_eq!(
        issue(json!({"sessionID": "ses", "outcome": {"type": "success", "result": {"files": [{"id": "file_1"}]}}})).unwrap(),
        "Expected a string matching the RegExp ^file_[a-f0-9-]{36}$\n  at [\"outcome\"][\"result\"][\"files\"][0][\"id\"]"
    );
    assert_eq!(
        issue(json!({"sessionID": "ses", "outcome": {"type": "failure", "code": "x"}})),
        None
    );
    let port = json!({"type": "object", "properties": {"port": {"type": "integer", "minimum": 1, "maximum": 65535}}, "required": ["port"]});
    assert_eq!(
        schema_issue(&port, &json!({"port": 0})).unwrap(),
        "Expected a value between 1 and 65535\n  at [\"port\"]"
    );
}

#[test]
fn prefix_patterns() {
    assert_eq!(starts_with_prefix("^ses").as_deref(), Some("ses"));
    assert_eq!(starts_with_prefix("^msg_").as_deref(), Some("msg_"));
    assert_eq!(starts_with_prefix("^[^#]+$"), None);
}
