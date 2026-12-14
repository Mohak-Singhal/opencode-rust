//! v2.4.6 `fix(ai): preserve continuation when output budget changes` (#68610); vectors from upstream
//! `test/provider/openai-responses.test.ts` "continues with a changed max_output_tokens" and "uses a full request
//! when max_output_tokens presence changes".

use super::*;
use serde_json::json;

fn object(v: Value) -> Object {
    match v {
        Value::Object(o) => o,
        _ => unreachable!(),
    }
}

fn first() -> Value {
    json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "First" }] })
}

fn next() -> Value {
    json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Second" }] })
}

fn request(limit: Option<u64>, input: Vec<Value>) -> Object {
    let mut r = object(json!({ "type": "response.create", "model": "gpt-5.2", "store": false }));
    if let Some(limit) = limit {
        r.insert("max_output_tokens".into(), json!(limit));
    }
    r.insert("input".into(), Value::Array(input));
    r
}

fn saved(request: Object) -> CheckpointValue {
    CheckpointValue {
        response_id: "resp_1".into(),
        request,
        output: vec![],
    }
}

#[test]
fn a_changed_output_budget_still_continues_incrementally() {
    let checkpoint = saved(request(Some(256_000), vec![first()]));
    assert_eq!(
        incremental(&request(Some(255_999), vec![first(), next()]), &checkpoint),
        Some(vec![next()])
    );
}

#[test]
fn adding_or_removing_the_output_budget_needs_a_full_request() {
    let with = saved(request(Some(256_000), vec![first()]));
    let without = saved(request(None, vec![first()]));
    assert_eq!(
        incremental(&request(None, vec![first(), next()]), &with),
        None,
        "removed"
    );
    assert_eq!(
        incremental(&request(Some(256_000), vec![first(), next()]), &without),
        None,
        "added"
    );
    assert_eq!(
        incremental(&request(None, vec![first(), next()]), &without),
        Some(vec![next()]),
        "absent on both"
    );
}
