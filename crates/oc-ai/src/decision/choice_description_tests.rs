//! v2.4.6 `fix(ai): send an empty description for choice options without one` (#68743).

use crate::json::Object;
use serde_json::{Value, json};

fn object(v: Value) -> Object {
    match v {
        Value::Object(o) => o,
        _ => unreachable!(),
    }
}

#[test]
fn openai_decision_choices_get_an_empty_description() {
    let question = object(json!({
        "name": "area", "type": "choice", "instructions": "Pick one",
        "choices": [{ "value": "ui" }, { "value": "payments", "description": "Money" }, { "value": "x", "description": null }]
    }));
    let sent = super::openai::choice_with_descriptions(&question);
    assert_eq!(
        sent.get("choices"),
        Some(&json!([
            { "value": "ui", "description": "" },
            { "value": "payments", "description": "Money" },
            { "value": "x", "description": "" }
        ]))
    );
}

#[test]
fn system_one_choice_criteria_default_to_an_empty_string() {
    let question = object(json!({
        "name": "area", "type": "choice", "instructions": "Pick one",
        "choices": [{ "value": "ui" }, { "value": "payments", "description": "Money" }]
    }));
    let encoded = super::system_one::encode_questions(&[question]).unwrap();
    assert_eq!(
        encoded.get("area").and_then(|q| q.get("criteria")),
        Some(&json!({ "ui": "", "payments": "Money" }))
    );
}
