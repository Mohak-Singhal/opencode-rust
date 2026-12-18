//! Unit tests for `goal`.

use super::*;

#[test]
fn unquotes_matching_pairs_only() {
    assert_eq!(unquote("\"Ship the release\""), "Ship the release");
    assert_eq!(unquote("“ Ship ”"), "Ship");
    assert_eq!(unquote("‘a’"), "a");
    assert_eq!(unquote("\"mixed'"), "\"mixed'");
    assert_eq!(unquote("“a\""), "“a\"");
    assert_eq!(unquote("\""), "\"");
    assert_eq!(unquote("plain"), "plain");
}

#[test]
fn renders_once() {
    assert_eq!(
        render("a ${x} ${y} ${x}", &[("x", "${y}"), ("y", "2")]),
        "a ${y} 2 ${y}"
    );
    assert_eq!(
        render("${missing} $ {x} ${", &[("x", "1")]),
        "${missing} $ {x} ${"
    );
}

#[test]
fn truncates_by_utf16_units() {
    assert_eq!(truncate("a  b\n\tc", 60), "a b c");
    assert_eq!(truncate("abcdef", 4), "abc…");
    assert_eq!(truncate("abcd", 4), "abcd");
}

#[test]
fn parses_verdicts() {
    assert_eq!(
        parse_verdict("```json\n{\"verdict\":\"done\",\"reason\":\"ok\"}\n```"),
        Some(Verdict {
            verdict: "done".into(),
            reason: "ok".into(),
            next_step: None
        })
    );
    assert_eq!(
        parse_verdict("{\"verdict\":\"maybe\",\"reason\":\"x\"}"),
        None
    );
    assert_eq!(parse_verdict("{\"verdict\":\"done\"}"), None);
    assert_eq!(
        parse_verdict("{\"verdict\":\"done\",\"reason\":\"x\",\"next_step\":null}"),
        None
    );
    assert_eq!(parse_verdict("Looks good"), None);
}

#[test]
fn spreads_append_new_keys_and_encode_in_schema_order() {
    let goal = Goal::decode(&json!({"updatedAt": 1, "boot": "b", "maxRounds": 50, "rounds": 0, "status": "active", "objective": "o", "id": "i", "extra": 1})).unwrap();
    assert_eq!(
        goal.stored().to_string(),
        r#"{"id":"i","objective":"o","status":"active","rounds":0,"maxRounds":50,"boot":"b","updatedAt":1}"#
    );
    let next = goal.with(vec![
        ("rounds", json!(1)),
        ("stalls", json!(0)),
        ("reason", json!("r")),
        ("updatedAt", json!(2)),
    ]);
    assert_eq!(
        next.stored().to_string(),
        r#"{"id":"i","objective":"o","status":"active","rounds":1,"maxRounds":50,"boot":"b","updatedAt":2,"stalls":0,"reason":"r"}"#
    );
    assert_eq!(
        next.encoded().to_string(),
        r#"{"id":"i","objective":"o","status":"active","reason":"r","rounds":1,"maxRounds":50,"stalls":0,"boot":"b","updatedAt":2}"#
    );
    assert!(Goal::decode(&json!({"id": "i"})).is_none());
}

#[test]
fn reminder_goes_before_the_last_user_message() {
    let mut messages = vec![
        LlmMessage::user_text("first"),
        LlmMessage::assistant(vec![ContentPart::text("ok")]),
        LlmMessage::user_text("Carry on"),
    ];
    let goal = Goal::new(vec![("objective", json!("Make <CI> green"))]);
    let text = render(REMINDER, &[("objective", &escape(goal.objective()))]);
    assert!(text.contains("<untrusted_objective>\nMake &lt;CI&gt; green\n</untrusted_objective>"));
    let at = messages.len() - 1;
    messages.insert(at, LlmMessage::user_text(text));
    assert_eq!(messages.len(), 4);
}

#[test]
fn same_revision_and_monotonic_updated_at() {
    let g = Goal::new(vec![
        ("id", json!("g1")),
        ("objective", json!("obj")),
        ("status", json!("active")),
        ("rounds", json!(1)),
        ("maxRounds", json!(50)),
        ("boot", json!("b1")),
        ("updatedAt", json!(9_999_999_999_999i64)),
    ]);
    assert!(same_revision(Some(&g), &g));
    let bumped = next_updated_at(&g);
    assert!(bumped > g.updated_at());
    let g2 = g.with(vec![("updatedAt", number(bumped))]);
    assert!(!same_revision(Some(&g2), &g));
    assert!(!same_revision(None, &g));
}
