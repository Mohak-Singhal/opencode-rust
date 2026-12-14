//! Unit tests for `validate`.

use super::*;
use serde_json::json;

fn read_schema() -> Value {
    json!({"type":"object","properties":{"path":{"type":"string","description":"File or directory to read"},"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":0}},"required":["path"],"additionalProperties":false})
}

fn messages(schema: &Value, value: Value, flavor: Flavor) -> Vec<(String, String)> {
    validate(schema, &value, flavor)
        .into_iter()
        .map(|i| (i.path_text(), i.message))
        .collect()
}

#[test]
fn effect_messages_match_runtime() {
    let schema = read_schema();
    assert_eq!(
        messages(&schema, json!({}), Flavor::Effect),
        vec![("path".into(), "Missing key".into())]
    );
    assert_eq!(
        messages(
            &schema,
            json!({"path": 1, "offset": -1, "limit": 1.5, "extra": true}),
            Flavor::Effect
        ),
        vec![
            ("path".into(), "Expected string".into()),
            (
                "offset".into(),
                "Expected a value greater than or equal to 0".into()
            ),
            ("limit".into(), "Expected an integer".into()),
        ]
    );
    assert_eq!(
        messages(&schema, json!("str"), Flavor::Effect),
        vec![("root".into(), "Expected object".into())]
    );
    assert_eq!(
        messages(&schema, json!(null), Flavor::Effect),
        vec![("root".into(), "Expected object".into())]
    );
    assert_eq!(
        messages(&schema, json!({"path":"a","offset":"x"}), Flavor::Effect),
        vec![("offset".into(), "Expected number".into())]
    );
    assert_eq!(
        messages(
            &schema,
            json!({"path":"x","limit":1.5,"offset":-1.5}),
            Flavor::Effect
        ),
        vec![
            ("offset".into(), "Expected an integer".into()),
            (
                "offset".into(),
                "Expected a value greater than or equal to 0".into()
            ),
            ("limit".into(), "Expected an integer".into()),
        ]
    );
}

#[test]
fn nested_and_enums() {
    let q = json!({"type":"object","properties":{"questions":{"type":"array","items":{"type":"object","properties":{"question":{"type":"string"},"header":{"type":"string"},"options":{"type":"array","items":{"type":"object","properties":{"label":{"type":"string"},"description":{"type":"string"}},"required":["label","description"],"additionalProperties":false}},"multiple":{"type":"boolean"}},"required":["question","header","options"],"additionalProperties":false},"minItems":1}},"required":["questions"],"additionalProperties":false});
    assert_eq!(
        messages(&q, json!({"questions": []}), Flavor::Effect),
        vec![(
            "questions".into(),
            "Expected a value with a length of at least 1".into()
        )]
    );
    assert_eq!(
        messages(&q, json!({"questions": [{"question": 1}]}), Flavor::Effect),
        vec![
            ("questions[0].question".into(), "Expected string".into()),
            ("questions[0].header".into(), "Missing key".into()),
            ("questions[0].options".into(), "Missing key".into()),
        ]
    );
    assert_eq!(
        messages(
            &q,
            json!({"questions":[{"question":"q","header":"h","options":[{"label":1}],"multiple":null}]}),
            Flavor::Effect
        ),
        vec![
            (
                "questions[0].options[0].label".into(),
                "Expected string".into()
            ),
            (
                "questions[0].options[0].description".into(),
                "Missing key".into()
            ),
            ("questions[0].multiple".into(), "Expected boolean".into()),
        ]
    );
    let w = json!({"type":"object","properties":{"url":{"type":"string"},"format":{"type":"string","enum":["text","markdown","html"]},"timeout":{"type":"number","exclusiveMinimum":0,"maximum":120}},"required":["url"],"additionalProperties":false});
    assert_eq!(
        messages(
            &w,
            json!({"url":"x","format":"pdf","timeout":0}),
            Flavor::Effect
        ),
        vec![
            (
                "format".into(),
                "Expected \"text\" | \"markdown\" | \"html\"".into()
            ),
            ("timeout".into(), "Expected a value greater than 0".into()),
        ]
    );
    assert_eq!(
        messages(&w, json!({"url":"x","timeout":121}), Flavor::Effect),
        vec![(
            "timeout".into(),
            "Expected a value less than or equal to 120".into()
        )]
    );
}

#[test]
fn between_and_pattern() {
    let m = json!({"type":"object","properties":{"all":{"type":"boolean"},"limit":{"type":"integer","minimum":1,"maximum":100},"offset":{"type":"integer","minimum":0}},"additionalProperties":false});
    assert_eq!(
        messages(&m, json!({"limit":0,"offset":-1,"all":"x"}), Flavor::Effect),
        vec![
            ("all".into(), "Expected boolean".into()),
            ("limit".into(), "Expected a value between 1 and 100".into()),
            (
                "offset".into(),
                "Expected a value greater than or equal to 0".into()
            ),
        ]
    );
    let s = json!({"type":"object","properties":{"sessionID":{"type":"string","pattern":"^ses"},"title":{"type":"string","minLength":1}},"required":["title"]});
    assert_eq!(
        messages(&s, json!({"title":"","sessionID":"abc"}), Flavor::Effect),
        vec![
            (
                "sessionID".into(),
                "Expected a string starting with \"ses\"".into()
            ),
            (
                "title".into(),
                "Expected a value with a length of at least 1".into()
            ),
        ]
    );
    // Raw JSON schemas with patterns are not validated at all.
    assert!(messages(&s, json!({"title": 5}), Flavor::Json).is_empty());
}

#[test]
fn json_flavor_messages() {
    let s = |p: Value| json!({"type":"object","properties":{"a": p}});
    assert_eq!(
        messages(
            &s(json!({"type":"string","maxLength":3})),
            json!({"a":"xxxxx"}),
            Flavor::Json
        ),
        vec![(
            "a".into(),
            "Expected a string with at most 3 code points".into()
        )]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"string","minLength":2})),
            json!({"a":"x"}),
            Flavor::Json
        ),
        vec![(
            "a".into(),
            "Expected a string with at least 2 code points".into()
        )]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"number","minimum":1,"maximum":3})),
            json!({"a":5}),
            Flavor::Json
        ),
        vec![(
            "a".into(),
            "Expected a value less than or equal to 3".into()
        )]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"array","items":{"type":"string"},"minItems":2})),
            json!({"a":[1]}),
            Flavor::Json
        ),
        vec![("a[0]".into(), "Expected string".into())]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"array","maxItems":1})),
            json!({"a":[1,2]}),
            Flavor::Json
        ),
        vec![(
            "a".into(),
            "Expected a value with a length of at most 1".into()
        )]
    );
    assert_eq!(
        messages(&s(json!({"enum":["x",1]})), json!({"a":"y"}), Flavor::Json),
        vec![("a".into(), "Expected \"x\" | 1".into())]
    );
    assert_eq!(
        messages(&s(json!({"const":"x"})), json!({"a":"y"}), Flavor::Json),
        vec![("a".into(), "Expected \"x\"".into())]
    );
    assert_eq!(
        messages(
            &s(json!({"type":["string","null"]})),
            json!({"a":1}),
            Flavor::Json
        ),
        vec![("a".into(), "Expected string | null".into())]
    );
    assert_eq!(
        messages(
            &s(json!({"anyOf":[{"type":"string"},{"type":"number"}]})),
            json!({"a":true}),
            Flavor::Json
        ),
        vec![("a".into(), "Expected string | number".into())]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"number","multipleOf":2})),
            json!({"a":3}),
            Flavor::Json
        ),
        vec![(
            "a".into(),
            "Expected a value that is a multiple of 2".into()
        )]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"array","uniqueItems":true})),
            json!({"a":[1,1]}),
            Flavor::Json
        ),
        vec![("a".into(), "Expected an array with unique items".into())]
    );
    assert_eq!(
        messages(
            &s(json!({"type":"object","additionalProperties":{"type":"number"}})),
            json!({"a":{"x":"s"}}),
            Flavor::Json
        ),
        vec![("a.x".into(), "Expected number".into())]
    );
    assert_eq!(
        messages(
            &json!({"type":"object","properties":{"a":{"type":"number"},"b":{"type":"string"}},"required":["b"]}),
            json!({"a":"1"}),
            Flavor::Json
        ),
        vec![
            ("a".into(), "Expected number".into()),
            ("b".into(), "Missing key".into())
        ]
    );
    assert_eq!(
        messages(
            &json!({"type":"object","required":["a"]}),
            json!({}),
            Flavor::Json
        ),
        vec![("a".into(), "Missing key".into())]
    );
    assert_eq!(
        messages(
            &s(
                json!({"anyOf":[{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]},{"type":"number"}]})
            ),
            json!({"a":{}}),
            Flavor::Json
        ),
        vec![("a.x".into(), "Missing key".into())]
    );
    assert_eq!(
        messages(
            &json!({"type":"object","properties":{"a":{"$ref":"#/definitions/X"}},"definitions":{"X":{"type":"number"}}}),
            json!({"a":"s"}),
            Flavor::Json
        ),
        vec![("a".into(), "Expected X".into())]
    );
    assert!(messages(&json!({}), json!(5), Flavor::Json).is_empty());
}

#[test]
fn formats_issue_list() {
    let issues: Vec<Issue> = (0..7)
        .map(|i| Issue::new(vec![PathSegment::Key(format!("k{i}"))], "Missing key"))
        .collect();
    let text = format_input_issues("read", &issues, &json!({"a": 1}));
    assert_eq!(
        text,
        "Invalid arguments for tool \"read\":\n- k0: Missing key\n- k1: Missing key\n- k2: Missing key\n- k3: Missing key\n- k4: Missing key\n- ...and 2 more issues\n\nArguments provided:\n{\n  \"a\": 1\n}\n\nUpdate the arguments and call the tool again."
    );
    let six: Vec<Issue> = issues[..6].to_vec();
    assert!(format_input_issues("x", &six, &json!({})).contains("- ...and 1 more issue\n"));
    let root = vec![Issue::new(vec![], "Expected object")];
    assert!(
        format_input_issues("x", &root, &json!("s"))
            .starts_with("Invalid arguments for tool \"x\":\n- root: Expected object")
    );
}
