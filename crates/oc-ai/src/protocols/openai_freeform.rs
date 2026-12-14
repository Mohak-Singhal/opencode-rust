//! Freeform tools as OpenAI custom tools, shared by Responses and Chat Completions (`protocols/openai-freeform.ts`):
//! <https://platform.openai.com/docs/guides/function-calling#custom-tools>. Calls keep the normal `{ field: raw }`
//! input everywhere else; only the wire carries raw text.

use super::shared::flatten_tools;
use crate::types::{Freeform, LLMRequest, ToolDefinition};
use indexmap::IndexMap;
use serde_json::Value;

mod lark;
mod raw;

use lark::{describe, line_grammar, value_rule};
pub use lark::{grammar, grammar_for};
pub use raw::{
    close, from_raw, keeps_item_id, metadata, parse, settle, stream_delta, stream_start, to_raw,
    to_raw_with_header,
};

#[cfg(test)]
use crate::json::encode;
#[cfg(test)]
use crate::protocols::tool_stream::{StreamKey, ToolStream};
#[cfg(test)]
use crate::types::LLMEvent;
#[cfg(test)]
use lark::{escape_lark_regex_slashes, minimum};
#[cfg(test)]
use serde_json::json;

/// A tool that goes out as a custom tool.
#[derive(Debug, Clone, PartialEq)]
pub struct Custom {
    /// The tool's one required string parameter, which the raw text fills.
    pub field: String,
    pub format: Freeform,
    /// Other arguments encoded on an options header line.
    pub options: Option<Options>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptionField {
    pub name: String,
    pub schema: Value,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub fields: Vec<OptionField>,
    pub description: String,
    pub grammar: Option<String>,
}

pub const PREFIX: &str = "// @options:";

/// How a tool goes out: a custom tool when it declares `freeform` with one required string parameter.
pub fn resolve(tool: &ToolDefinition) -> Option<Custom> {
    let field = ToolDefinition::freeform_field_with(&tool.input_schema, tool.freeform.as_ref())?;
    let format = tool.freeform.as_ref()?;
    if tool.native.is_some() {
        return None;
    }
    let properties = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)?;
    let required = tool.input_schema.get("required").and_then(Value::as_array);
    let fields: Vec<OptionField> = properties
        .iter()
        .filter(|(name, _)| *name != &field)
        .map(|(name, schema)| OptionField {
            name: name.clone(),
            schema: schema.clone(),
            required: required.is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str() == Some(name.as_str()))
            }),
        })
        .collect();
    let options = if fields.is_empty() {
        None
    } else {
        let rules: Option<Vec<String>> = fields
            .iter()
            .map(|entry| value_rule(&entry.schema))
            .collect();
        let rules = rules?;
        Some(Options {
            description: describe(&field, &fields),
            grammar: Some(line_grammar(&fields, &rules, format)),
            fields,
        })
    };
    Some(Custom {
        field,
        format: format.clone(),
        options,
    })
}

pub fn description(tool: &ToolDefinition, custom: &Custom) -> String {
    custom
        .options
        .as_ref()
        .map(|options| format!("{}\n\n{}", tool.description, options.description))
        .unwrap_or_else(|| tool.description.clone())
}

pub fn resolve_with_formats(
    tool: &ToolDefinition,
    formats: &[crate::types::FreeformFormat],
) -> Option<Custom> {
    let mut result = resolve(tool)?;
    if !formats.contains(&result.format.format()) {
        return None;
    }
    if let Some(options) = &mut result.options
        && !formats.contains(&crate::types::FreeformFormat::Lark)
    {
        if !matches!(result.format, Freeform::Text { .. }) {
            return None;
        }
        options.grammar = None;
    }
    Some(result)
}

/// Custom tools in this request, by flattened tool name.
pub fn tools(request: &LLMRequest) -> IndexMap<String, Custom> {
    let formats = request
        .model
        .route
        .freeform_formats
        .as_deref()
        .unwrap_or(&[]);
    let mut declared = request.tools.clone();
    for change in request
        .messages
        .iter()
        .filter_map(|message| message.tools.as_ref())
    {
        declared.extend(change.add.iter().cloned());
    }
    flatten_tools(&declared)
        .iter()
        .filter_map(|tool| {
            resolve_with_formats(tool, formats).map(|custom| (tool.name.clone(), custom))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::tool_stream::PendingTool;

    fn custom() -> Custom {
        Custom {
            field: "code".into(),
            format: Freeform::Text { field: None },
            options: None,
        }
    }

    fn input_schema() -> Value {
        json!({"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"], "additionalProperties": false})
    }

    fn tool(f: impl FnOnce(&mut ToolDefinition)) -> ToolDefinition {
        let mut t = ToolDefinition::new("run", "Run code", input_schema())
            .with_freeform(Some(Freeform::Text { field: None }));
        f(&mut t);
        t
    }

    const RAW: [&str; 3] = ["say \"hi\"\n\tdone\\", "naïve 😀 \u{2028}", "\u{0000} }{ ]"];

    /// openai-freeform.test.ts "resolves a freeform tool to its string field".
    #[test]
    fn resolves_a_freeform_tool_to_its_string_field() {
        assert_eq!(resolve(&tool(|_| {})), Some(custom()));
        assert_eq!(resolve(&tool(|t| t.freeform = None)), None);
        assert_eq!(
            resolve(&tool(
                |t| t.native = Some(json!({"openai": {}}).as_object().cloned().unwrap())
            )),
            None
        );
        assert_eq!(
            resolve(&tool(
                |t| t.input_schema["properties"] = json!({"code": {"type": "number"}})
            )),
            None
        );
        assert_eq!(
            resolve(&tool(|t| t.input_schema["required"] = json!([]))),
            None
        );
    }

    #[test]
    fn multi_parameter_custom_tools_require_supported_formats_and_preserve_headers() {
        let schema = json!({
            "type":"object",
            "properties": {
                "code": {"type":"string"},
                "timeout": {"type":"integer","minimum":1,"description":"Milliseconds"},
                "dryRun": {"type":"boolean"},
                "mode": {"enum":["safe","fast"]}
            },
            "required":["code","timeout"]
        });
        let tool =
            ToolDefinition::new("run", "Execute", schema).with_freeform(Some(Freeform::Text {
                field: Some("code".into()),
            }));
        let text = crate::types::FreeformFormat::Text;
        let lark = crate::types::FreeformFormat::Lark;
        let custom = resolve_with_formats(&tool, &[text, lark]).unwrap();
        assert_eq!(custom.field, "code");
        assert_eq!(custom.options.as_ref().unwrap().fields.len(), 3);
        assert!(
            custom
                .options
                .as_ref()
                .unwrap()
                .grammar
                .as_ref()
                .unwrap()
                .contains("ff_line")
        );
        assert!(description(&tool, &custom).contains("timeout"));
        let without_lark = resolve_with_formats(&tool, &[text]).unwrap();
        assert_eq!(grammar_for(&without_lark), None);
        assert_eq!(resolve_with_formats(&tool, &[lark]), None);
        let header = "// @options: {\"timeout\": 5000, \"dryRun\": true}";
        let input = format!("{header}\nprint('hello')");
        let (decoded, saved) = parse(Some(&custom), &input);
        assert_eq!(saved.as_deref(), Some(header));
        assert_eq!(
            serde_json::from_str::<Value>(&decoded).unwrap(),
            json!({"timeout":5000,"dryRun":true,"code":"print('hello')"})
        );
        let canonical = serde_json::from_str::<Value>(&decoded).unwrap();
        assert_eq!(to_raw_with_header(&custom, &canonical, Some(header)), input);
        let changed = json!({"timeout":5001,"dryRun":true,"code":"print('hello')"});
        assert_ne!(to_raw_with_header(&custom, &changed, Some(header)), input);
        assert_eq!(
            parse(Some(&custom), "// @options: {bad}\nprint(1)").0,
            "// @options: {bad}\nprint(1)"
        );
        assert_eq!(
            parse(Some(&custom), "print(1)").0,
            encode(&json!({"code":"print(1)"}))
        );
        assert!(resolve_with_formats(&tool, &[]).is_none());
    }

    #[test]
    fn complex_freeform_requires_lark_and_rejects_unrepresentable_options() {
        let schema = json!({"type":"object","properties":{"source":{"type":"string"},"count":{"type":"integer","minimum":0}},"required":["source","count"]});
        let regex = ToolDefinition::new("test", "Test", schema.clone()).with_freeform(Some(
            Freeform::Regex {
                pattern: "[A-Z]+".into(),
                field: Some("source".into()),
            },
        ));
        let formats = [
            crate::types::FreeformFormat::Regex,
            crate::types::FreeformFormat::Lark,
        ];
        let custom = resolve_with_formats(&regex, &formats).unwrap();
        assert_eq!(grammar_for(&custom).unwrap()["syntax"], "lark");
        assert!(resolve_with_formats(&regex, &formats[..1]).is_none());
        let invalid = ToolDefinition::new("test","Test",json!({"type":"object","properties":{"source":{"type":"string"},"nested":{"type":"object"}},"required":["source"]}))
            .with_freeform(Some(Freeform::Text {field:Some("source".into())}));
        assert!(
            resolve_with_formats(
                &invalid,
                &[
                    crate::types::FreeformFormat::Text,
                    crate::types::FreeformFormat::Lark
                ]
            )
            .is_none()
        );
    }

    #[test]
    fn upstream_freeform_description_and_grammar_prefix_match() {
        let schema = json!({"type":"object",
            "properties":{"code":{"type":"string"},
                          "timeout":{"type":"integer","exclusiveMinimum":0,"description":"How long to wait."},
                          "background":{"type":"boolean"}},
            "required":["code"]});
        let tool =
            ToolDefinition::new("run", "Run code", schema).with_freeform(Some(Freeform::Text {
                field: Some("code".into()),
            }));
        let resolved = resolve_with_formats(
            &tool,
            &[
                crate::types::FreeformFormat::Text,
                crate::types::FreeformFormat::Lark,
            ],
        )
        .unwrap();
        assert_eq!(
            description(&tool, &resolved),
            "Run code\n\nTo set the parameters below, start with a \u{60}// @options:\u{60} line holding a JSON object of them, then write \u{60}code\u{60} from the next line. Leave the line out to use the defaults.\n- \u{60}timeout\u{60} (integer): How long to wait.\n- \u{60}background\u{60} (boolean)\nFor example:\n// @options: {\u{22}background\u{22}: true}\n<code>"
        );
        let grammar = resolved.options.unwrap().grammar.unwrap();
        assert_eq!(
            grammar.lines().next(),
            Some("start: ff_line ff_body | ff_plain")
        );
        assert!(grammar.contains("ff_body: /[\\s\\S]+/"), "{grammar}");
    }

    #[test]
    fn lark_regex_slashes_escape_only_when_needed() {
        assert_eq!(escape_lark_regex_slashes("foo/bar"), r"foo\/bar");
        assert_eq!(escape_lark_regex_slashes(r"foo\/bar"), r"foo\/bar");
        assert_eq!(escape_lark_regex_slashes(r"foo\d+/bar"), r"foo\d+\/bar");
    }

    #[test]
    fn lark_body_rule_is_renamed_without_corrupting_its_syntax() {
        let schema = json!({"type":"object","properties":{"code":{"type":"string"},"background":{"type":"boolean"}},"required":["code"]});
        let tool =
            ToolDefinition::new("run", "Run code", schema).with_freeform(Some(Freeform::Lark {
                grammar: "start: patch LF\npatch: \"*** \" /(.+)/\n%import common.LF".into(),
                field: Some("code".into()),
            }));
        let custom = resolve_with_formats(&tool, &[crate::types::FreeformFormat::Lark]).unwrap();
        let grammar = custom.options.unwrap().grammar.unwrap();
        assert!(grammar.contains("fb_start: patch LF"), "{grammar}");
        assert!(!grammar.contains("1fb_start2"), "{grammar}");
        assert!(grammar.contains("%import common.LF"), "{grammar}");
    }

    /// openai-freeform.test.ts "converts between raw text and the JSON input".
    #[test]
    fn converts_between_raw_text_and_the_json_input() {
        for raw in RAW {
            let encoded = from_raw(Some(&custom()), raw);
            let parsed: Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(parsed, json!({"code": raw}));
            assert_eq!(to_raw(&custom(), &parsed), raw);
        }
        assert_eq!(from_raw(None, "x"), r#"{"input":"x"}"#);
        assert_eq!(to_raw(&custom(), &json!({"code": 1})), r#"{"code":1}"#);
    }

    /// openai-freeform.test.ts "streams raw chunks as JSON fragments that add up to the input" (split at every
    /// character; Rust strings hold no lone surrogates).
    #[test]
    fn streams_raw_chunks_as_json_fragments_that_add_up_to_the_input() {
        for raw in RAW {
            let mut fragments = vec![stream_start(Some(&custom()), "")];
            fragments.extend(raw.chars().map(|c| stream_delta(&c.to_string())));
            let mut tools = ToolStream::new("test");
            tools.start(
                StreamKey::from("ctc_1"),
                PendingTool {
                    input: fragments.concat(),
                    ..PendingTool::new("call_1", "run")
                },
            );
            let mut events = vec![];
            close(
                &mut tools,
                &[StreamKey::from("ctc_1")],
                Some((Some(&custom()), raw)),
                &mut events,
            );
            assert_eq!(events.len(), 1);
            assert!(matches!(&events[0], LLMEvent::ToolInputDelta { text, .. } if text == "\"}"));
            let input: Value =
                serde_json::from_str(&tools.get(&StreamKey::from("ctc_1")).unwrap().input).unwrap();
            assert_eq!(input, json!({"code": raw}));
        }
    }

    /// openai-freeform.test.ts "leaves a call open when the final input disagrees with the streamed one".
    #[test]
    fn leaves_a_call_open_when_the_final_input_disagrees() {
        let mut tools = ToolStream::new("test");
        tools.start(
            StreamKey::from("ctc_1"),
            PendingTool {
                input: stream_start(Some(&custom()), "partial"),
                ..PendingTool::new("call_1", "run")
            },
        );
        let before = tools.get(&StreamKey::from("ctc_1")).cloned();
        let mut events = vec![];
        close(
            &mut tools,
            &[StreamKey::from("ctc_1"), StreamKey::from("missing")],
            Some((Some(&custom()), "different")),
            &mut events,
        );
        assert!(events.is_empty());
        assert_eq!(tools.get(&StreamKey::from("ctc_1")).cloned(), before);
        close(&mut tools, &[StreamKey::from("ctc_1")], None, &mut events);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, LLMEvent::ToolInputDelta { .. }))
                .count(),
            1
        );
    }

    /// openai-freeform.test.ts "keeps an item id only while the call type is unchanged".
    #[test]
    fn keeps_an_item_id_only_while_the_call_type_is_unchanged() {
        let pm = |value: Value| json!({"openai": value}).as_object().cloned().unwrap();
        let custom_call = pm(metadata("ctc_1", true));
        let function_call = pm(metadata("fc_1", false));
        assert!(keeps_item_id(Some(&custom_call), "openai", true));
        assert!(!keeps_item_id(Some(&custom_call), "openai", false));
        assert!(keeps_item_id(Some(&function_call), "openai", false));
        assert!(!keeps_item_id(Some(&function_call), "openai", true));
        assert!(keeps_item_id(None, "openai", false));
    }
}
