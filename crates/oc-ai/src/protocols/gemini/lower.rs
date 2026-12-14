//! Lowering of messages into Gemini `contents`, provider-options decoding and request body assembly.

use super::{
    Fields, MIN_THINKING_BUDGET, SKIP_THOUGHT_SIGNATURE_VALIDATOR, media_part,
    omits_function_call_ids, routes_legacy_tool_media, tool_media,
};
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared;
use crate::protocols::shared::{
    ToolChoiceMode, fit_thinking_budget, flatten_tool_request, match_tool_choice, tool_result_text,
    unsupported_content, wrapped_system_update,
};
use crate::types::{ContentPart, LLMRequest, ProviderMetadata, Role, ToolResultValue};
use serde_json::{Value, json};

fn signature(pm: Option<&ProviderMetadata>, key: &str) -> Option<String> {
    pm?.get(key)?
        .as_object()?
        .get("thoughtSignature")?
        .as_str()
        .map(String::from)
}

fn with_sig(mut o: Object, sig: Option<String>) -> Value {
    if let Some(s) = sig {
        o.insert("thoughtSignature".into(), json!(s));
    }
    Value::Object(o)
}

fn has_function_response(content: &Value) -> bool {
    content
        .get("parts")
        .and_then(Value::as_array)
        .map(|p| p.iter().any(|i| i.get("functionResponse").is_some()))
        .unwrap_or(false)
}

fn lower_messages(request: &LLMRequest) -> Result<Vec<Value>, AIError> {
    let mut contents: Vec<Value> = vec![];
    let key = request.metadata_key();
    let model = request.model.id.as_str();
    let omit_ids = omits_function_call_ids(model);
    let legacy = routes_legacy_tool_media(model);
    let mut pending_media: Option<Vec<Value>> = None;
    for message in &request.messages {
        if message.role != Role::Tool
            && let Some(media) = pending_media.take()
        {
            let mut parts = vec![json!({"text": "Attached media from tool result:"})];
            parts.extend(media);
            contents.push(json!({"role": "user", "parts": parts}));
        }
        match message.role {
            Role::System => {
                let part = wrapped_system_update("Gemini", message)?;
                let merge = contents
                    .last()
                    .map(|c| {
                        c.get("role").and_then(Value::as_str) == Some("user")
                            && !has_function_response(c)
                    })
                    .unwrap_or(false);
                if merge {
                    let last = contents.last_mut().unwrap();
                    match last.get_mut("parts").and_then(Value::as_array_mut) {
                        Some(parts) => parts.push(json!({"text": part.text})),
                        None => *last = json!({"role": "user", "parts": [{"text": part.text}]}),
                    }
                } else {
                    contents.push(json!({"role": "user", "parts": [{"text": part.text}]}));
                }
            }
            Role::User => {
                let mut parts = vec![];
                for part in &message.content {
                    match part {
                        ContentPart::Text(t) => parts.push(json!({"text": t.text})),
                        ContentPart::Media(m) => parts.push(media_part("Gemini", &m.media)?),
                        _ => {
                            return Err(unsupported_content(
                                "Gemini",
                                Role::User,
                                &["text", "media"],
                            ));
                        }
                    }
                }
                contents.push(json!({"role": "user", "parts": parts}));
            }
            Role::Assistant => {
                let mut parts = vec![];
                let mut has_signed = false;
                for part in &message.content {
                    match part {
                        ContentPart::Text(t) => {
                            let mut o = Object::new();
                            o.insert("text".into(), json!(t.text));
                            parts.push(with_sig(o, signature(t.provider_metadata.as_ref(), &key)));
                        }
                        ContentPart::Media(m) => {
                            let lowered = media_part("Gemini", &m.media)?;
                            parts.push(with_sig(
                                lowered.as_object().unwrap().clone(),
                                signature(m.provider_metadata.as_ref(), &key),
                            ));
                        }
                        ContentPart::Reasoning(r) => {
                            let mut o = Object::new();
                            o.insert("text".into(), json!(r.text));
                            o.insert("thought".into(), json!(true));
                            parts.push(with_sig(o, signature(r.provider_metadata.as_ref(), &key)));
                        }
                        ContentPart::ToolCall(c) => {
                            let mut call = Object::new();
                            if !omit_ids {
                                call.insert("id".into(), json!(c.id));
                            }
                            call.insert("name".into(), json!(c.name));
                            if !c.input.is_null() {
                                call.insert("args".into(), c.input.clone());
                            }
                            let sig = signature(c.provider_metadata.as_ref(), &key);
                            let resolved = sig.clone().or_else(|| {
                                (!has_signed).then(|| SKIP_THOUGHT_SIGNATURE_VALIDATOR.to_string())
                            });
                            let mut o = Object::new();
                            o.insert("functionCall".into(), Value::Object(call));
                            parts.push(with_sig(o, resolved));
                            if sig.is_some() {
                                has_signed = true;
                            }
                        }
                        _ => {
                            return Err(unsupported_content(
                                "Gemini",
                                Role::Assistant,
                                &["text", "reasoning", "tool-call", "media"],
                            ));
                        }
                    }
                }
                contents.push(json!({"role": "model", "parts": parts}));
            }
            Role::Tool => {
                let mut parts = vec![];
                for part in &message.content {
                    let ContentPart::ToolResult(r) = part else {
                        return Err(unsupported_content("Gemini", Role::Tool, &["tool-result"]));
                    };
                    let mut response = Object::new();
                    if !omit_ids {
                        response.insert("id".into(), json!(r.id));
                    }
                    response.insert("name".into(), json!(r.name));
                    match &r.result {
                        ToolResultValue::Content(items) => {
                            let (texts, files) = shared::content_text_and_files(items);
                            let mut media = vec![];
                            for (uri, mime, name) in files {
                                let value = media_part("Gemini", &tool_media(uri, mime, name))?;
                                // Nested fileData can be accepted without the model seeing the video, even on
                                // newer Gemini models.
                                if legacy || value.get("fileData").is_some() {
                                    pending_media.get_or_insert_with(Vec::new).push(value);
                                } else {
                                    media.push(value);
                                }
                            }
                            response.insert(
                                "response".into(),
                                json!({"name": r.name, "content": texts.join("\n")}),
                            );
                            if !media.is_empty() {
                                response.insert("parts".into(), Value::Array(media));
                            }
                        }
                        other => {
                            response.insert(
                                "response".into(),
                                json!({"name": r.name, "content": tool_result_text(other)}),
                            );
                        }
                    }
                    parts.push(json!({"functionResponse": response}));
                }
                let merge = contents
                    .last()
                    .map(|c| {
                        c.get("role").and_then(Value::as_str) == Some("user")
                            && has_function_response(c)
                    })
                    .unwrap_or(false);
                if merge {
                    contents.last_mut().unwrap()["parts"]
                        .as_array_mut()
                        .unwrap()
                        .extend(parts);
                } else {
                    contents.push(json!({"role": "user", "parts": parts}));
                }
            }
        }
    }
    if let Some(media) = pending_media.take() {
        let mut parts = vec![json!({"text": "Attached media from tool result:"})];
        parts.extend(media);
        contents.push(json!({"role": "user", "parts": parts}));
    }
    Ok(contents)
}

/// The lenient `safetySettings` provider option (`GeminiGenerateContent.SafetySetting` array): `{category, threshold}`
/// strings, or absent when malformed.
pub fn safety_settings(request: &LLMRequest) -> Option<Value> {
    request
        .po("safetySettings")
        .and_then(Value::as_array)
        .filter(|a| a.iter().all(|s| s.get("category").map(Value::is_string).unwrap_or(false) && s.get("threshold").map(Value::is_string).unwrap_or(false)))
        .map(|a| Value::Array(a.iter().map(|s| json!({"category": s["category"].clone(), "threshold": s["threshold"].clone()})).collect()))
}

/// Lenient Gemini provider options.
struct Options {
    cached_content: Option<Value>,
    safety_settings: Option<Value>,
    service_tier: Option<Value>,
    thinking_config: Option<Object>,
}

fn decode_options(request: &LLMRequest) -> Options {
    let cached_content = request
        .po("cachedContent")
        .filter(|v| v.is_string())
        .cloned();
    let safety_settings = safety_settings(request);
    let service_tier = request.po("serviceTier").filter(|v| v.is_string()).cloned();
    let thinking_config = request
        .po("thinkingConfig")
        .and_then(Value::as_object)
        .map(|tc| {
            let mut out = Object::new();
            if let Some(b) = tc.get("thinkingBudget").filter(|v| v.is_number()) {
                out.insert("thinkingBudget".into(), b.clone());
            }
            if let Some(b) = tc.get("includeThoughts").filter(|v| v.is_boolean()) {
                out.insert("includeThoughts".into(), b.clone());
            }
            if let Some(b) = tc.get("thinkingLevel").filter(|v| v.is_string()) {
                out.insert("thinkingLevel".into(), b.clone());
            }
            out
        });
    Options {
        cached_content,
        safety_settings,
        service_tier,
        thinking_config,
    }
}

/// Ordered Gemini body fields.
pub fn body_fields(request: &LLMRequest) -> Result<Fields, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let (tools, flattened) = flatten_tool_request(request);
    let has_tools = !tools.is_empty();
    let g = request.generation_options();
    let options = decode_options(request);
    let thinking = options.thinking_config.map(|tc| {
        let mut out = tc.clone();
        out.insert(
            "includeThoughts".into(),
            tc.get("includeThoughts").cloned().unwrap_or(json!(true)),
        );
        match tc.get("thinkingBudget").and_then(Value::as_f64) {
            Some(b) => out.insert(
                "thinkingBudget".into(),
                num(fit_thinking_budget(b, g.max_tokens, MIN_THINKING_BUDGET)),
            ),
            None => out.shift_remove("thinkingBudget"),
        };
        if tc.get("thinkingBudget").is_none() {
            // `thinkingBudget: undefined` appended after includeThoughts → omitted.
        }
        Value::Object(out)
    });
    let mut gc = Object::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            gc.insert(k.into(), v);
        }
    };
    put("maxOutputTokens", g.max_tokens.map(num));
    put("temperature", g.temperature.map(num));
    put("topP", g.top_p.map(num));
    put("topK", g.top_k.map(num));
    put("frequencyPenalty", g.frequency_penalty.map(num));
    put("presencePenalty", g.presence_penalty.map(num));
    put("seed", g.seed.map(num));
    put("stopSequences", g.stop.clone().map(|s| json!(s)));
    put("thinkingConfig", thinking);
    let tool_config = match (&request.tool_choice, has_tools) {
        (Some(choice), true) => Some(match match_tool_choice("Gemini", choice)? {
            ToolChoiceMode::Auto => json!({"functionCallingConfig": {"mode": "AUTO"}}),
            ToolChoiceMode::None => json!({"functionCallingConfig": {"mode": "NONE"}}),
            ToolChoiceMode::Required => json!({"functionCallingConfig": {"mode": "ANY"}}),
            ToolChoiceMode::Tool(name) => {
                json!({"functionCallingConfig": {"mode": "ANY", "allowedFunctionNames": [name]}})
            }
        }),
        _ => None,
    };
    let mut f = Fields::new();
    f.insert("cachedContent".into(), options.cached_content);
    f.insert(
        "contents".into(),
        Some(Value::Array(lower_messages(&flattened)?)),
    );
    f.insert("safetySettings".into(), options.safety_settings);
    f.insert("serviceTier".into(), options.service_tier);
    f.insert(
        "systemInstruction".into(),
        if request.system.is_empty() { None } else { Some(json!({"parts": request.system.iter().map(|p| json!({"text": p.text})).collect::<Vec<_>>()})) },
    );
    f.insert(
        "tools".into(),
        if has_tools {
            Some(json!([{"functionDeclarations": tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parametersJsonSchema": Value::Object(t.input_schema.clone())})).collect::<Vec<_>>()}]))
        } else {
            None
        },
    );
    f.insert("toolConfig".into(), tool_config);
    f.insert(
        "generationConfig".into(),
        if gc.is_empty() {
            None
        } else {
            Some(Value::Object(gc))
        },
    );
    Ok(f)
}
