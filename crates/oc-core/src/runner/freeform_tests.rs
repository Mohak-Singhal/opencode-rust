//! Tests for freeform tool formats in model requests.

use super::*;
use oc_schema::{Freeform, FreeformFormat};
use serde_json::{Value, json};

/// session-model-request-hooks.test.ts "advertises only supported freeform formats without removing tools or
/// changing the shared definitions" (2.3.0).
#[test]
fn advertises_only_supported_freeform_formats() {
    let input_schema = json!({ "type": "object", "properties": { "value": { "type": "string" } }, "required": ["value"] });
    let formats = [
        Freeform::Text { field: None },
        Freeform::Regex {
            pattern: "[0-9]+".into(),
            field: None,
        },
        Freeform::Lark {
            grammar: "start: \"x\"".into(),
            field: None,
        },
    ];
    let definitions: Vec<oc_tools::ToolDefinition> = formats
        .iter()
        .map(|f| {
            oc_tools::ToolDefinition::new(f.format().as_str(), "", input_schema.clone())
                .with_freeform(Some(f.clone()))
        })
        .collect();
    let cases: [&[FreeformFormat]; 4] = [
        &[],
        &[],
        &[FreeformFormat::Text, FreeformFormat::Lark],
        &[FreeformFormat::Regex],
    ];
    for supported in cases {
        let tools: Vec<(String, Value, Option<Freeform>)> = definitions
            .iter()
            .cloned()
            .map(|d| request_tool(d, supported))
            .map(|t| (t.name, Value::Object(t.input_schema), t.freeform))
            .collect();
        let expected: Vec<(String, Value, Option<Freeform>)> = formats
            .iter()
            .map(|f| {
                (
                    f.format().as_str().to_string(),
                    input_schema.clone(),
                    supported.contains(&f.format()).then(|| f.clone()),
                )
            })
            .collect();
        assert_eq!(tools, expected);
    }
    // The shared definitions keep their encoding.
    assert!(definitions.iter().all(|d| d.freeform.is_some()));
}
