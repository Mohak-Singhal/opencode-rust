//! Unit tests for `crate::compile`.

use super::schema::object_root;
use super::*;
use serde_json::{Value, json};

fn tool_call(id: &str) -> ContentPart {
    ContentPart::ToolCall(ToolCallPart {
        id: id.into(),
        name: "read".into(),
        namespace: None,
        input: json!({}),
        provider_executed: None,
        cache: None,
        metadata: None,
        provider_metadata: None,
    })
}

#[test]
fn missing_tool_results_inserted() {
    let messages = vec![
        Message::user_text("hi"),
        Message::assistant(vec![tool_call("a"), tool_call("b")]),
        Message::system("update"),
        Message::user_text("next"),
    ];
    let out = normalize_tool_history(&messages);
    assert_eq!(out.len(), 5);
    assert_eq!(out[2].role, Role::Tool);
    assert_eq!(out[2].content.len(), 2);
    assert_eq!(out[3].role, Role::System);
    match &out[2].content[0] {
        ContentPart::ToolResult(r) => {
            assert_eq!(r.result, ToolResultValue::error("Tool result missing"))
        }
        _ => panic!(),
    }
}

#[test]
fn object_root_type_first() {
    let schema = json!({"properties": {"a": {"type": "string"}}})
        .as_object()
        .unwrap()
        .clone();
    let root = object_root(&schema);
    assert_eq!(
        serde_json::to_string(&root).unwrap(),
        r#"{"type":"object","properties":{"a":{"type":"string"}}}"#
    );
    let schema = json!({"type":"object","not":{"type":"null"},"properties":{}})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        serde_json::to_string(&object_root(&schema)).unwrap(),
        r#"{"type":"object","properties":{}}"#
    );
}

#[test]
fn gemini_schema_normalization() {
    let schema = json!({
        "type": "object",
        "properties": {"a": {"type": "number", "minimum": 1, "exclusiveMinimum": true}, "t": {"type":"array","items":[{"type":"string"}]}},
        "required": ["a", "missing"]
    });
    let out = gemini_schema(schema.as_object().unwrap());
    assert_eq!(
        Value::Object(out),
        json!({"type":"object","properties":{"a":{"type":"number","exclusiveMinimum":1},"t":{"type":"array","prefixItems":[{"type":"string"}]}},"required":["a"]})
    );
    let recursive =
        json!({"type":"object","properties":{"child":{"$ref":"#"}},"required":["child"]});
    let out = gemini_schema(recursive.as_object().unwrap());
    assert_eq!(
        Value::Object(out),
        json!({"type":"object","properties":{"child":{}},"required":["child"]})
    );
}

#[test]
fn moonshot_enum_type() {
    let schema = json!({"type":"object","properties":{"mode":{"enum":["a",null]},"t":{"prefixItems":[{"type":"string"}]}}});
    let out = moonshot_schema(schema.as_object().unwrap());
    assert_eq!(
        Value::Object(out),
        json!({"type":"object","properties":{"mode":{"type":["string","null"],"enum":["a",null]},"t":{"items":{"type":"string"}}}})
    );
}

// tool-schema-projection.test.ts "moonshot strips $ref siblings and converts tuple arrays to a schema object"
#[test]
fn moonshot_tuples_values_and_keyword_like_names() {
    let schema = json!({
        "type": "object",
        "properties": {
            "linked": { "$ref": "#/$defs/Linked", "description": "drop me" },
            "tuple": { "type": "array", "items": [{ "type": "string" }, { "type": "number" }] },
            "prefixTuple": { "type": "array", "prefixItems": [{ "type": "boolean" }, { "type": "string" }] },
            "closedTuple": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "number" }], "items": false },
            "restTuple": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "number" } },
            "prefixItems": { "type": "string" },
            "unevaluatedItems": { "type": "boolean" },
            "items": { "type": "array", "items": { "type": "string" } },
            "cart": {
                "type": "object",
                "default": { "items": ["a", "b"], "$ref": "#/literal", "count": 1 },
                "const": { "enum": ["literal"] },
                "examples": [{ "items": ["x", "y"] }],
            },
        },
        "dependentRequired": { "items": ["cart"] },
        "dependencies": { "items": ["cart"], "prefixItems": { "required": ["items"] } },
    });
    let expected = json!({
        "type": "object",
        "properties": {
            "linked": { "$ref": "#/$defs/Linked" },
            "tuple": { "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "number" }] } },
            "prefixTuple": { "type": "array", "items": { "anyOf": [{ "type": "boolean" }, { "type": "string" }] } },
            "closedTuple": { "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "number" }] } },
            "restTuple": { "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "number" }] } },
            "prefixItems": { "type": "string" },
            "unevaluatedItems": { "type": "boolean" },
            "items": { "type": "array", "items": { "type": "string" } },
            "cart": {
                "type": "object",
                "default": { "items": ["a", "b"], "$ref": "#/literal", "count": 1 },
                "const": { "enum": ["literal"] },
                "examples": [{ "items": ["x", "y"] }],
            },
        },
        "dependentRequired": { "items": ["cart"] },
        "dependencies": { "items": ["cart"], "prefixItems": { "required": ["items"] } },
    });
    assert_eq!(
        Value::Object(moonshot_schema(schema.as_object().unwrap())),
        expected
    );
}

#[test]
fn unsupported_sampling_knobs_are_dropped() {
    use crate::protocols::openai_chat;
    use crate::route::{Endpoint, Framing, Route};
    let route = Route::new(
        "test",
        openai_chat::protocol(),
        Endpoint::new(Some("http://127.0.0.1:1"), "/chat"),
        Framing::Sse,
    );
    let mut model = route.model("test-model").expect("model");
    model.temperature = Some(false);
    model.top_p = Some(false);
    model.top_k = Some(true);
    let mut request = LLMRequest::new(model);
    request.generation = Some(GenerationOptions {
        temperature: Some(0.7),
        top_p: Some(0.9),
        top_k: Some(40.0),
        ..Default::default()
    });
    let resolved = resolve_request_options(&request);
    let generation = resolved.generation.expect("generation");
    assert_eq!(generation.temperature, None, "temperature dropped");
    assert_eq!(generation.top_p, None, "topP dropped");
    assert_eq!(generation.top_k, Some(40.0), "supported knob kept");
}
