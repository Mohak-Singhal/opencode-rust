//! Freeform tools as OpenAI custom tools, shared by Responses and Chat Completions (`protocols/openai-freeform.ts`):
//! <https://platform.openai.com/docs/guides/function-calling#custom-tools>. Calls keep the normal `{ field: raw }`
//! input everywhere else; only the wire carries raw text.

use super::shared::flatten_tools;
use super::tool_stream::{StreamKey, ToolStream};
use crate::json::{Object, encode};
use crate::types::{Freeform, LLMEvent, LLMRequest, ProviderMetadata, ToolDefinition};
use indexmap::IndexMap;
use serde_json::{Value, json};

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

fn minimum(schema: &Value) -> f64 {
    schema
        .get("minimum")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NEG_INFINITY)
        .max(
            schema
                .get("exclusiveMinimum")
                .and_then(Value::as_f64)
                .map(|n| n + 1.0)
                .unwrap_or(f64::NEG_INFINITY),
        )
}

fn value_rule(schema: &Value) -> Option<String> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if values.is_empty() {
            return None;
        }
        return Some(format!(
            "({})",
            values
                .iter()
                .map(|v| lark_string(&encode(v)))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    match schema.get("type").and_then(Value::as_str)? {
        "boolean" => Some(r#"("true" | "false")"#.into()),
        "number" => Some(r#"/-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/"#.into()),
        "string" => Some(r#"/"(?:[^"\\\x00-\x1f]|\\["\\\/bfnrt]|\\u[0-9a-fA-F]{4})*"/"#.into()),
        "integer" if minimum(schema) >= 1.0 => Some(r#"/[1-9][0-9]*/"#.into()),
        "integer" if minimum(schema) >= 0.0 => Some(r#"/0|[1-9][0-9]*/"#.into()),
        "integer" => Some(r#"/-?(?:0|[1-9][0-9]*)/"#.into()),
        _ => None,
    }
}

fn lark_string(text: &str) -> String {
    encode(&json!(text))
}

fn describe(field: &str, fields: &[OptionField]) -> String {
    let required: Vec<&OptionField> = fields.iter().filter(|entry| entry.required).collect();
    let example: Vec<&OptionField> = if required.is_empty() {
        fields
            .iter()
            .find(|item| item.schema.get("type").and_then(Value::as_str) == Some("boolean"))
            .or_else(|| fields.first())
            .into_iter()
            .collect()
    } else {
        required
    };
    let mut out = vec![if fields.iter().any(|item| item.required) {
        format!(
            "Start with a \u{60}{PREFIX}\u{60} line holding a JSON object of the parameters below, then write \u{60}{field}\u{60} from the next line."
        )
    } else {
        format!(
            "To set the parameters below, start with a \u{60}{PREFIX}\u{60} line holding a JSON object of them, then write \u{60}{field}\u{60} from the next line. Leave the line out to use the defaults."
        )
    }];
    for item in fields {
        let kind = item
            .schema
            .get("enum")
            .and_then(Value::as_array)
            .map(|en| {
                format!(
                    "one of {}",
                    en.iter().map(encode).collect::<Vec<_>>().join(", ")
                )
            })
            .unwrap_or_else(|| {
                item.schema
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined")
                    .to_string()
            });
        let info = item
            .schema
            .get("description")
            .and_then(Value::as_str)
            .map(|desc| format!(": {desc}"))
            .unwrap_or_default();
        out.push(format!(
            "- \u{60}{}\u{60} ({}{}){}",
            item.name,
            kind,
            if item.required { ", required" } else { "" },
            info
        ));
    }
    out.push("For example:".into());
    let sample = |schema: &Value| -> Value {
        if let Some(v) = schema
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            return v.clone();
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("boolean") => json!(true),
            Some("string") => json!("..."),
            _ => {
                let number = minimum(schema).max(1.0);
                if number.fract() == 0.0 {
                    json!(number as i64)
                } else {
                    json!(number)
                }
            }
        }
    };
    out.push(format!(
        "{PREFIX} {{{}}}",
        example
            .iter()
            .map(|item| format!(
                "{}: {}",
                encode(&json!(item.name)),
                encode(&sample(&item.schema))
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push(format!("<{field}>"));
    out.join("\n")
}

fn not_starting_with(prefix: &str) -> String {
    let chars: Vec<char> = prefix.chars().collect();
    let escape_regex = |c: char| {
        if r"\^$.*+?()[]{}|/".contains(c) {
            format!("\\{c}")
        } else {
            c.to_string()
        }
    };
    let escape_class = |c: char| {
        if r"\]^-".contains(c) {
            format!("\\{c}")
        } else {
            c.to_string()
        }
    };
    let head = |end: usize| {
        chars[..end]
            .iter()
            .map(|c| escape_regex(*c))
            .collect::<String>()
    };
    let differing = chars
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}[^{}]", head(i), escape_class(*c)))
        .collect::<Vec<_>>()
        .join("|");
    let mut parts = vec![format!("(?:{differing})[\\s\\S]*")];
    parts.extend((1..chars.len()).map(head));
    parts.join("|")
}

fn escape_lark_regex_slashes(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'/') {
            out.push('\\');
            out.push('/');
            chars.next();
        } else if ch == '/' {
            out.push('\\');
            out.push('/');
        } else {
            out.push(ch);
        }
    }
    out
}

fn line_grammar(fields: &[OptionField], rules: &[String], format: &Freeform) -> String {
    let body = if matches!(format, Freeform::Text { .. }) {
        "ff_body"
    } else {
        "fb_start"
    };
    let plain = if matches!(format, Freeform::Text { .. }) {
        "ff_plain"
    } else {
        body
    };
    let optional = !fields.iter().any(|item| item.required);
    let mut lines = vec![
        format!(
            "start: ff_line {body}{}",
            if optional {
                format!(" | {plain}")
            } else {
                String::new()
            }
        ),
        format!(
            "ff_line: {} \" \"* \"{{\" \" \"* ff_pair (\" \"* \",\" \" \"* ff_pair)* \" \"* \"}}\" \"\\n\"",
            lark_string(PREFIX)
        ),
        format!(
            "ff_pair: {}",
            fields
                .iter()
                .enumerate()
                .map(|(i, item)| format!(
                    "{} \" \"* \":\" \" \"* {}",
                    lark_string(&encode(&json!(item.name))),
                    rules[i]
                ))
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    ];
    match format {
        Freeform::Text { .. } => {
            lines.push(r"ff_body: /[\s\S]+/".into());
            lines.push(format!("ff_plain: /{}/", not_starting_with(PREFIX)));
        }
        Freeform::Regex { pattern, .. } => lines.push(format!(
            "fb_start: /{}/",
            escape_lark_regex_slashes(pattern)
        )),
        Freeform::Lark { grammar, .. } => {
            let renamed = regex::Regex::new(r"(?m)^([ \t]*)start([ \t]*:)")
                .unwrap()
                .replace(grammar, "${1}fb_start${2}")
                .to_string();
            lines.push(renamed);
        }
    }
    lines.join("\n")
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
    if let Some(options) = &mut result.options {
        if !formats.contains(&crate::types::FreeformFormat::Lark) {
            if !matches!(result.format, Freeform::Text { .. }) {
                return None;
            }
            options.grammar = None;
        }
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

/// Model-facing grammar for a concrete custom tool.
pub fn grammar_for(custom: &Custom) -> Option<Object> {
    if let Some(options) = &custom.options {
        return options.grammar.as_ref().map(|definition| {
            let mut grammar = Object::new();
            grammar.insert("syntax".into(), json!("lark"));
            grammar.insert("definition".into(), json!(definition));
            grammar
        });
    }
    grammar(&custom.format)
}

/// The format's grammar (`{syntax, definition}`), or `None` for unconstrained text.
pub fn grammar(format: &Freeform) -> Option<Object> {
    let (syntax, definition) = match format {
        Freeform::Text { .. } => return None,
        Freeform::Regex { pattern, .. } => ("regex", pattern),
        Freeform::Lark { grammar, .. } => ("lark", grammar),
    };
    let mut o = Object::new();
    o.insert("syntax".into(), json!(syntax));
    o.insert("definition".into(), json!(definition));
    Some(o)
}

/// Replay raw input, preserving the original options header only when its decoded fields are unchanged.
pub fn to_raw(custom: &Custom, input: &Value) -> String {
    to_raw_with_header(custom, input, None)
}

pub fn to_raw_with_header(custom: &Custom, input: &Value, header: Option<&str>) -> String {
    let Some(object) = input.as_object() else {
        return if input.is_null() {
            "{}".into()
        } else {
            encode(input)
        };
    };
    let Some(value) = object.get(&custom.field).and_then(Value::as_str) else {
        return encode(input);
    };
    let Some(options) = &custom.options else {
        return value.to_string();
    };
    let picked: Object = options
        .fields
        .iter()
        .filter_map(|f| object.get(&f.name).map(|v| (f.name.clone(), v.clone())))
        .collect();
    if picked.is_empty() {
        return value.to_string();
    }
    let saved = header
        .filter(|h| h.starts_with(PREFIX))
        .and_then(|h| serde_json::from_str::<Value>(&h[PREFIX.len()..]).ok())
        .and_then(|v| v.as_object().cloned());
    let same = saved.as_ref().is_some_and(|obj| {
        let selected: Object = options
            .fields
            .iter()
            .filter_map(|f| obj.get(&f.name).map(|v| (f.name.clone(), v.clone())))
            .collect();
        selected == picked
    });
    format!(
        "{}\n{}",
        if same {
            header.unwrap().to_string()
        } else {
            format!("{PREFIX} {}", encode(&Value::Object(picked)))
        },
        value
    )
}

/// Parse one raw custom input. The tool schema validates option types and required fields later.
pub fn parse(custom: Option<&Custom>, raw: &str) -> (String, Option<String>) {
    let Some(custom) = custom else {
        return (encode(&json!({"input":raw})), None);
    };
    let Some(index) = raw.find('\n') else {
        return (encode(&json!({custom.field.clone(): raw})), None);
    };
    if custom.options.is_none() || !raw.starts_with(PREFIX) {
        return (encode(&json!({custom.field.clone(): raw})), None);
    }
    let header = &raw[..index];
    let Some(mut options) = serde_json::from_str::<Value>(&header[PREFIX.len()..])
        .ok()
        .and_then(|v| v.as_object().cloned())
    else {
        return (raw.to_string(), None);
    };
    options.insert(custom.field.clone(), json!(&raw[index + 1..]));
    (encode(&Value::Object(options)), Some(header.to_string()))
}

fn field(custom: Option<&Custom>) -> &str {
    custom.map(|c| c.field.as_str()).unwrap_or("input")
}

/// JSON arguments for a raw call. A call to an undeclared custom tool fills `input`.
pub fn from_raw(custom: Option<&Custom>, raw: &str) -> String {
    parse(custom, raw).0
}

// Streamed raw text is re-encoded as JSON-argument fragments, so the tool-input events match a JSON tool's.

/// The opening fragment, `{"field":"`, followed by the escaped first text.
pub fn stream_start(custom: Option<&Custom>, raw: &str) -> String {
    format!(
        "{{{}:\"{}",
        encode(&json!(field(custom))),
        stream_delta(raw)
    )
}

/// One raw chunk as the inside of a JSON string.
pub fn stream_delta(raw: &str) -> String {
    let encoded = encode(&json!(raw));
    encoded[1..encoded.len() - 1].to_string()
}

const STREAM_END: &str = "\"}";

/// Close the JSON fragment of each open custom call. With a `final` raw input, a call only closes when its fragments
/// decode to it, so an authoritative final input that disagrees replaces the streamed one instead.
pub fn close(
    tools: &mut ToolStream,
    keys: &[StreamKey],
    final_input: Option<(Option<&Custom>, &str)>,
    events: &mut Vec<LLMEvent>,
) {
    for key in keys {
        let Some(pending) = tools.get(key) else {
            continue;
        };
        if let Some((custom, raw)) = final_input {
            let streamed = serde_json::from_str::<Value>(&format!("{}{STREAM_END}", pending.input))
                .ok()
                .filter(Value::is_object);
            let value = streamed.as_ref().and_then(|s| s.get(field(custom)));
            if value.and_then(Value::as_str) != Some(raw) {
                continue;
            }
        }
        tools.append(key.clone(), STREAM_END, events);
    }
}

/// Settle streamed raw custom arguments into their canonical JSON input and store
/// the exact header for replay after the closing fragment has been emitted.
pub fn settle(
    tools: &mut ToolStream,
    keys: &[StreamKey],
    custom: &IndexMap<String, Custom>,
    metadata_key: &str,
) {
    for key in keys {
        let Some(pending) = tools.tools.get_mut(key) else {
            continue;
        };
        let Some(definition) = custom.get(&pending.name) else {
            continue;
        };
        let Some(raw) = serde_json::from_str::<Value>(&pending.input)
            .ok()
            .and_then(|value| {
                value
                    .get(&definition.field)
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        else {
            continue;
        };
        let (input, header) = parse(Some(definition), &raw);
        pending.input = input;
        if let Some(header) = header {
            let metadata = pending.provider_metadata.get_or_insert_with(Object::new);
            let mut inner = metadata
                .get(metadata_key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            inner.insert("header".into(), json!(header));
            metadata.insert(metadata_key.to_owned(), Value::Object(inner));
        }
    }
}

/// Provider metadata marking a call that arrived as a custom tool call.
pub fn metadata(item_id: &str, custom: bool) -> Value {
    if custom {
        json!({"itemId": item_id, "custom": true})
    } else {
        json!({"itemId": item_id})
    }
}

/// Whether a replayed call keeps its item id: only when it goes out as the type it arrived as, since OpenAI item ids
/// name their type (`fc_`, `ctc_`). The `call_id` always survives.
pub fn keeps_item_id(
    provider_metadata: Option<&ProviderMetadata>,
    key: &str,
    custom: bool,
) -> bool {
    let arrived_custom = provider_metadata
        .and_then(|pm| pm.get(key))
        .and_then(|m| m.get("custom"))
        == Some(&Value::Bool(true));
    arrived_custom == custom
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
