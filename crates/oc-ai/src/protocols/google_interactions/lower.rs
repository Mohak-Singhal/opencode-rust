//! Lowering of messages into Interactions input turns and request body assembly ([`body`]).

use super::{ADAPTER, media_content};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared;
use crate::protocols::shared::{
    ToolChoiceMode, flatten_tool_request, match_tool_choice, tool_result_text, unsupported_content,
    wrapped_system_update,
};
use crate::types::{ContentPart, LLMRequest, ProviderMetadata, Role, ToolContent, ToolResultValue};
use indexmap::IndexMap;
use serde_json::{Value, json};

const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";

fn signature(pm: Option<&ProviderMetadata>, key: &str) -> Option<String> {
    pm?.get(key)?
        .as_object()?
        .get("interactionSignature")?
        .as_str()
        .map(String::from)
}

fn lower_messages(request: &LLMRequest) -> Result<Vec<Value>, AIError> {
    let mut steps: Vec<Value> = vec![];
    let key = request.metadata_key();
    for message in &request.messages {
        if message.role == Role::System {
            let part = wrapped_system_update("Google Interactions", message)?;
            steps.push(
                json!({"type": "user_input", "content": [{"type": "text", "text": part.text}]}),
            );
            continue;
        }
        let start = steps.len();
        let step_type = if message.role == Role::Assistant {
            "model_output"
        } else {
            "user_input"
        };
        let append = |steps: &mut Vec<Value>, content: Value| {
            if steps.len() > start
                && steps
                    .last()
                    .and_then(|l| l.get("type"))
                    .and_then(Value::as_str)
                    == Some(step_type)
            {
                steps.last_mut().expect("last() matched above")["content"]
                    .as_array_mut()
                    .expect("steps are built with a content array")
                    .push(content);
            } else {
                steps.push(json!({"type": step_type, "content": [content]}));
            }
        };
        let mut has_signed_step = false;
        for part in &message.content {
            if message.role == Role::Tool {
                let ContentPart::ToolResult(r) = part else {
                    return Err(unsupported_content(ADAPTER, Role::Tool, &["tool-result"]));
                };
                let result = match &r.result {
                    ToolResultValue::Json(v) if v.is_object() => v.clone(),
                    ToolResultValue::Content(items) => Value::Array(
                        items
                            .iter()
                            .map(|i| match i {
                                ToolContent::Text { text } => {
                                    Ok(json!({"type": "text", "text": text}))
                                }
                                ToolContent::File { uri, mime, name } => {
                                    media_content(&crate::protocols::gemini::tool_media(
                                        uri,
                                        mime,
                                        name.as_deref(),
                                    ))
                                }
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                    other => json!(tool_result_text(other)),
                };
                let mut o = Object::new();
                o.insert("type".into(), json!("function_result"));
                o.insert("call_id".into(), json!(r.id));
                o.insert("name".into(), json!(r.name));
                o.insert("result".into(), result);
                if matches!(r.result, ToolResultValue::Error(_)) {
                    o.insert("is_error".into(), json!(true));
                }
                steps.push(Value::Object(o));
                continue;
            }
            match part {
                ContentPart::Text(t) => append(&mut steps, json!({"type": "text", "text": t.text})),
                ContentPart::Media(m) => append(&mut steps, media_content(&m.media)?),
                ContentPart::Reasoning(r) if message.role == Role::Assistant => {
                    let mut o = Object::new();
                    o.insert("type".into(), json!("thought"));
                    if let Some(s) = signature(r.provider_metadata.as_ref(), &key) {
                        o.insert("signature".into(), json!(s));
                        has_signed_step = true;
                    }
                    if !r.text.is_empty() {
                        o.insert("summary".into(), json!([{"type": "text", "text": r.text}]));
                    }
                    steps.push(Value::Object(o));
                }
                ContentPart::ToolCall(c) if message.role == Role::Assistant => {
                    let mut o = Object::new();
                    o.insert("type".into(), json!("function_call"));
                    o.insert("id".into(), json!(c.id));
                    o.insert("name".into(), json!(c.name));
                    o.insert("arguments".into(), c.input.clone());
                    // Google documents this sentinel for replaying function calls after their
                    // original signature was lost.
                    match signature(c.provider_metadata.as_ref(), &key) {
                        Some(s) => {
                            o.insert("signature".into(), json!(s));
                            has_signed_step = true;
                        }
                        None if !has_signed_step => {
                            o.insert("signature".into(), json!(SKIP_THOUGHT_SIGNATURE_VALIDATOR));
                        }
                        None => {}
                    }
                    steps.push(Value::Object(o));
                }
                _ => {
                    let types: &[&str] = if message.role == Role::User {
                        &["text", "media"]
                    } else {
                        &["text", "media", "reasoning", "tool-call"]
                    };
                    return Err(unsupported_content(ADAPTER, message.role, types));
                }
            }
        }
    }
    Ok(steps)
}

fn lenient_str(request: &LLMRequest, key: &str) -> Option<Value> {
    request.po(key).filter(|v| v.is_string()).cloned()
}

pub fn body(request: &LLMRequest) -> Result<Value, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let (tools, flattened) = flatten_tool_request(request);
    if tools.iter().any(|t| t.native.is_some()) {
        return Err(AIError::invalid_request(
            "Google Interactions hosted tools are not supported",
        ));
    }
    let g = request.generation_options();
    if g.top_k.is_some() || g.frequency_penalty.is_some() || g.presence_penalty.is_some() {
        return Err(AIError::invalid_request(
            "Google Interactions does not support topK, frequencyPenalty, or presencePenalty",
        ));
    }
    let choice = match &request.tool_choice {
        None => None,
        Some(c) => Some(match match_tool_choice(ADAPTER, c)? {
            ToolChoiceMode::Auto => json!("auto"),
            ToolChoiceMode::None => json!("none"),
            ToolChoiceMode::Required => json!("any"),
            ToolChoiceMode::Tool(name) => {
                json!({"allowed_tools": {"mode": "any", "tools": [name]}})
            }
        }),
    };
    let mut gc = Object::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            gc.insert(k.into(), v);
        }
    };
    put("max_output_tokens", g.max_tokens.map(num));
    put("temperature", g.temperature.map(num));
    put("top_p", g.top_p.map(num));
    put("seed", g.seed.map(num));
    put("stop_sequences", g.stop.clone().map(|s| json!(s)));
    put("thinking_level", lenient_str(request, "thinkingLevel"));
    put(
        "thinking_summaries",
        lenient_str(request, "thinkingSummaries"),
    );
    put("tool_choice", choice);
    let mut f: IndexMap<String, Option<Value>> = IndexMap::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert(
        "input".into(),
        Some(Value::Array(lower_messages(&flattened)?)),
    );
    f.insert("stream".into(), Some(json!(true)));
    f.insert(
        "store".into(),
        Some(json!(request.po_bool("store").unwrap_or(false))),
    );
    f.insert(
        "previous_interaction_id".into(),
        lenient_str(request, "previousInteractionId"),
    );
    f.insert(
        "system_instruction".into(),
        if request.system.is_empty() {
            None
        } else {
            Some(json!(shared::join_text(
                request.system.iter().map(|p| p.text.as_str())
            )))
        },
    );
    f.insert("service_tier".into(), lenient_str(request, "serviceTier"));
    // Gemini's `safetySettings` provider option, spelled the Interactions way.
    f.insert(
        "safety_settings".into(),
        crate::protocols::gemini::safety_settings(request).and_then(|v| v.as_array().cloned()).map(|settings| {
            Value::Array(
                settings
                    .iter()
                    .map(|s| {
                        let category = s["category"].as_str().unwrap_or_default();
                        let category = category.strip_prefix("HARM_CATEGORY_").unwrap_or(category);
                        json!({"type": category.to_lowercase(), "threshold": s["threshold"].as_str().unwrap_or_default().to_lowercase()})
                    })
                    .collect(),
            )
        }),
    );
    f.insert(
        "tools".into(),
        if tools.is_empty() {
            None
        } else {
            Some(Value::Array(
                tools.iter().map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": Value::Object(t.input_schema.clone())})).collect(),
            ))
        },
    );
    f.insert("generation_config".into(), Some(Value::Object(gc)));
    Ok(Value::Object(
        f.into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    ))
}
