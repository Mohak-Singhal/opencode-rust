//! Unit tests for `automation::code`.

use super::*;

#[test]
fn a_truncated_return_value_fails_with_an_explanation() {
    let cut = serde_json::json!(
        "abc [result truncated: 40000 bytes exceeds the 32768-byte output limit; return a smaller value]"
    );
    assert_eq!(
        oversized_value_error(&cut, true).as_deref(),
        Some(
            "The automation's return value exceeded the 32768-byte output limit; return a smaller value"
        )
    );
    // Only logs were cut: the value is intact.
    assert_eq!(
        oversized_value_error(&serde_json::json!({"done": true}), true),
        None
    );
    assert_eq!(oversized_value_error(&cut, false), None);
}

fn failure(value: Value) -> String {
    decode_result(&value).unwrap_err()
}

/// Cases captured from 2.3.1's `Automation.decodeCodeResult` on Bun.
#[test]
fn decodes_code_results_like_effect() {
    assert_eq!(
        failure(json!("not-a-result")),
        "Expected Automation.CodeResult | null"
    );
    assert_eq!(failure(json!([])), "Expected Automation.CodeResult | null");
    assert_eq!(
        failure(json!(true)),
        "Expected Automation.CodeResult | null"
    );
    assert_eq!(
        failure(json!({"foo": 1})),
        "Expected no excess property\n  at [\"foo\"]"
    );
    assert_eq!(
        failure(json!({"done": "yes"})),
        "Expected boolean\n  at [\"done\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": " "}})),
        "Expected a string matching the RegExp \\S\n  at [\"send\"][\"prompt\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "x", "to": {"session": "ses_1"}}})),
        "Expected no excess property\n  at [\"send\"][\"to\"][\"session\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "x", "to": {"subagent": " "}}})),
        "Expected a string matching the RegExp \\S\n  at [\"send\"][\"to\"][\"subagent\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "x", "to": {"subagent": "general", "model": " "}}})),
        "Expected a string matching the RegExp \\S\n  at [\"send\"][\"to\"][\"model\"]"
    );
    assert_eq!(
        failure(json!({"send": "x"})),
        "Expected object\n  at [\"send\"]"
    );
    assert_eq!(
        failure(json!({"state": 1, "extra": true, "done": 3})),
        "Expected no excess property\n  at [\"extra\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": 5}})),
        "Expected string\n  at [\"send\"][\"prompt\"]"
    );
    assert_eq!(
        failure(json!({"send": {}})),
        "Missing key\n  at [\"send\"][\"prompt\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "x", "to": "y"}})),
        "Expected object\n  at [\"send\"][\"to\"]"
    );
    assert_eq!(
        failure(json!({"send": 5, "done": 3})),
        "Expected boolean\n  at [\"done\"]"
    );
    assert_eq!(
        failure(json!({"send": {"to": 1, "prompt": 5}})),
        "Expected string\n  at [\"send\"][\"prompt\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "x", "to": {}}})),
        "Missing key\n  at [\"send\"][\"to\"][\"subagent\"]"
    );
    assert_eq!(
        failure(json!({"send": {"prompt": "\u{a0}"}})),
        "Expected a string matching the RegExp \\S\n  at [\"send\"][\"prompt\"]"
    );
    assert_eq!(decode_result(&Value::Null), Ok((None, false, None)));
    assert_eq!(
        decode_result(&json!({"state": null})),
        Ok((Some(Value::Null), false, None))
    );
    assert_eq!(
        decode_result(
            &json!({"state": 1, "done": true, "send": {"prompt": "\n x", "to": {"subagent": "general", "model": "google/gemini#fast"}}})
        ),
        Ok((
            Some(json!(1)),
            true,
            Some(Send {
                prompt: "\n x".into(),
                subagent: Some("general".into()),
                model: Some("google/gemini#fast".into())
            })
        ))
    );
}

/// `extensionActions` (2.4.1, #65236): `fetch` needs `webfetch`; Bun's file APIs need `read`, `edit` (a write, or a
/// file handle used for anything but reading) and `external_directory`, even while `full_codemode` is off.
#[test]
fn programs_ask_for_their_extension_permissions() {
    let actions = |code: &str| scan(code).unwrap().actions;
    assert_eq!(
        actions("return await (await fetch(args)).text()"),
        vec!["webfetch"]
    );
    assert_eq!(
        actions("function fetch() {}; return fetch()"),
        Vec::<String>::new()
    );
    assert_eq!(
        actions("return Bun.file('a').text()"),
        vec!["read", "external_directory"]
    );
    assert_eq!(
        actions("await Bun.write('a', 'x')"),
        vec!["edit", "external_directory"]
    );
    assert_eq!(
        actions("Bun.file('a').slice(0, 2).writer()"),
        vec!["read", "edit", "external_directory"]
    );
    assert_eq!(
        actions("const f = Bun.file('a'); return f"),
        vec!["read", "edit", "external_directory"]
    );
    assert_eq!(
        actions("const b = require('bun'); return b"),
        vec!["read", "edit", "external_directory"]
    );
    assert_eq!(
        actions("const t = await tools.slack.read({}); return await fetch(t.url)"),
        vec!["webfetch"]
    );
    assert_eq!(
        scan("const t = await tools.slack.read({}); return t")
            .unwrap()
            .tools,
        vec!["slack.read"]
    );
    assert_eq!(
        scan("await tools.automation.pause({})").unwrap_err(),
        "Tool automation.pause cannot be used inside an automation"
    );
}

#[test]
fn bounds_output_in_utf8_bytes() {
    let text = "界".repeat(20_000);
    let bounded = bounded_output(&text);
    assert!(bounded.len() <= MAX_OUTPUT_BYTES);
    assert!(bounded.ends_with("界…"));
    assert_eq!(bounded_output("short"), "short");
    assert_eq!(handoff_output("Prompted ses_1", None), "Prompted ses_1");
    assert_eq!(
        handoff_output("Prompted ses_1", Some("log")),
        "Prompted ses_1\nlog"
    );
}
