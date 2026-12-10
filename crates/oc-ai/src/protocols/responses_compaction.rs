//! OpenAI Responses native compaction: restricted /responses/compact body and checkpoint decoding.
use super::{open_responses as base, openai_freeform, openai_responses, options};
use crate::error::AIError;
use crate::media::{MediaAsset, parse_data_url};
use crate::route::EndpointPath;
use crate::types::{
    CompactionPart, ContentPart, LLMRequest, MediaPart, Message, ProviderMetadata, ReasoningPart,
    Role, TextPart, Usage,
};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct Result {
    pub replacement: Vec<Message>,
    pub usage: Option<Usage>,
}
fn invalid(message: &str) -> AIError {
    AIError::invalid_output("openai-responses", message)
}
fn folded(request: &LLMRequest) -> LLMRequest {
    let mut source = request.clone();
    source.tools = crate::tool_updates::all_definitions(request);
    source
        .messages
        .retain(|item| crate::compile::effort_update(item).is_none());
    for item in &mut source.messages {
        item.tools = None;
    }
    source
}

pub fn body(request: &LLMRequest) -> std::result::Result<Value, AIError> {
    let source = folded(request);
    let mut fields = base::lower_conversation(&source, &openai_responses::adapter())?;
    base::lower_generation(request, &options::resolve(request), &mut fields);
    let custom = openai_freeform::tools(&source);
    if !source.tools.is_empty() {
        let lowered=source.tools.iter().map(|entry| match entry {
            crate::types::ToolEntry::Tool(tool) => match custom.get(&tool.name) {
                Some(c) => Ok(base::lower_custom_tool(tool,c)),
                None => base::lower_tool(openai_responses::NAME,tool),
            },
            crate::types::ToolEntry::Namespace(ns) => Ok(json!({
                "type":"namespace","name":ns.name,"description":ns.description.clone().unwrap_or_else(||format!("Tools in the {} namespace.",ns.name)),
                "tools":super::shared::flatten_tools(&ns.tools).iter().map(|tool|base::lower_tool(openai_responses::NAME,tool))
                    .collect::<std::result::Result<Vec<_>,_>>()?,
            })),
        }).collect::<std::result::Result<Vec<_>,AIError>>()?;
        fields.insert("tools".into(), Some(Value::Array(lowered)));
    }
    const KEYS: &[&str] = &[
        "model",
        "input",
        "instructions",
        "previous_response_id",
        "service_tier",
        "reasoning",
        "text",
        "include",
        "parallel_tool_calls",
        "tools",
        "prompt_cache_key",
        "prompt_cache_retention",
        "prompt_cache_options",
    ];
    Ok(Value::Object(
        fields
            .into_iter()
            .filter_map(|(key, value)| KEYS.contains(&key.as_str()).then_some((key, value?)))
            .collect(),
    ))
}

pub fn endpoint(request: &LLMRequest) -> LLMRequest {
    let mut copy = request.clone();
    copy.model = copy.model.map_route(|mut route| {
        let original = route.endpoint.path.clone();
        route.endpoint.path = EndpointPath::Dynamic(Arc::new(move |request, body| {
            let path = match &original {
                EndpointPath::Static(path) => path.clone(),
                EndpointPath::Dynamic(callback) => callback(request, body),
            };
            format!("{}/compact", path.trim_end_matches('/'))
        }));
        route
    });
    copy
}

pub fn validate_body(body: &Value) -> std::result::Result<(), AIError> {
    let fail = || AIError::invalid_request("Invalid native compaction body");
    let object = body.as_object().ok_or_else(fail)?;
    if object.get("model").and_then(Value::as_str).is_none()
        || object.get("input").and_then(Value::as_array).is_none()
    {
        return Err(fail());
    }
    for (key, value) in object {
        let valid = match key.as_str() {
            "model"
            | "instructions"
            | "previous_response_id"
            | "service_tier"
            | "prompt_cache_key"
            | "prompt_cache_retention" => value.is_string() || value.is_null(),
            "input" | "tools" => value.is_array(),
            "reasoning" | "text" | "prompt_cache_options" => value.is_object(),
            "include" => value
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string)),
            "parallel_tool_calls" => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err(fail());
        }
    }
    Ok(())
}

fn metadata(key: &str, value: Value) -> ProviderMetadata {
    let mut out = ProviderMetadata::new();
    out.insert(key.into(), value);
    out
}
fn media(source: &str, fallback: &str) -> MediaAsset {
    parse_data_url(source).unwrap_or_else(|| {
        if source.starts_with("https://") || source.starts_with("http://") {
            MediaAsset::url(source, Some(fallback.to_owned()))
        } else {
            MediaAsset::base64(source, fallback)
        }
    })
}
fn message(item: &Value, request: &LLMRequest) -> std::result::Result<Option<Message>, AIError> {
    let typ = item
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Invalid compaction output type"))?;
    let id = item.get("id").and_then(Value::as_str);
    let key = base::metadata_key(request);
    match typ {
        "compaction" => {
            let encrypted = item
                .get("encrypted_content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("Missing encrypted checkpoint"))?;
            Ok(Some(Message::assistant(vec![ContentPart::Compaction(
                CompactionPart {
                    provider: request.model.provider.clone(),
                    id: id.map(str::to_owned),
                    encrypted: Some(encrypted.to_owned()),
                    text: None,
                },
            )])))
        }
        "reasoning" => {
            let summary = item
                .get("summary")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("Invalid reasoning summary"))?;
            let encrypted = item.get("encrypted_content").cloned();
            let parts = if summary.is_empty() {
                vec![json!({"text":""})]
            } else {
                summary.clone()
            };
            let mut content = vec![];
            for part in parts {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Invalid reasoning text"))?;
                let mut meta = serde_json::Map::new();
                if let Some(id) = id {
                    meta.insert("itemId".into(), json!(id));
                }
                if let Some(encrypted) = encrypted.clone() {
                    meta.insert("reasoningEncryptedContent".into(), encrypted);
                }
                content.push(ContentPart::Reasoning(ReasoningPart {
                    text: text.into(),
                    encrypted: None,
                    cache: None,
                    metadata: None,
                    provider_metadata: Some(metadata(&key, Value::Object(meta))),
                }));
            }
            Ok(Some(Message::assistant(content)))
        }
        "message" => {
            let role = match item.get("role").and_then(Value::as_str) {
                Some("developer") => return Ok(None),
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                _ => return Err(invalid("Invalid compaction message role")),
            };
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("Missing compaction message content"))?;
            let mut content = vec![];
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text") => {
                        let text = part
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("Missing compaction text"))?;
                        content.push(ContentPart::Text(TextPart {
                            text: text.into(),
                            cache: None,
                            metadata: None,
                            provider_metadata: None,
                        }));
                    }
                    Some("input_image" | "input_file") if role == Role::User => {
                        let value = part
                            .get("image_url")
                            .or_else(|| part.get("file_url"))
                            .or_else(|| part.get("file_data"))
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("Invalid compacted media"))?;
                        let mime =
                            if part.get("type").and_then(Value::as_str) == Some("input_image") {
                                "image/*"
                            } else {
                                "application/octet-stream"
                            };
                        content.push(ContentPart::Media(MediaPart {
                            media: Box::new(media(value, mime)),
                            filename: part
                                .get("filename")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            cache: None,
                            metadata: None,
                            provider_metadata: part
                                .get("detail")
                                .map(|v| metadata(&key, json!({"detail":v}))),
                        }));
                    }
                    _ => return Err(invalid("Invalid compacted content part")),
                }
            }
            let mut out = Message::new(role, content);
            let mut provider = serde_json::Map::new();
            if let Some(id) = id {
                provider.insert("itemId".into(), json!(id));
            }
            provider.insert("type".into(), json!("message"));
            for name in ["status", "phase"] {
                if let Some(value) = item.get(name).filter(|value| !value.is_null()) {
                    provider.insert(name.into(), value.clone());
                }
            }
            out.provider_metadata = Some(metadata(&key, Value::Object(provider)));
            Ok(Some(out))
        }
        _ => Err(invalid("Unsupported compaction output item")),
    }
}
pub fn decode(response: &Value, request: &LLMRequest) -> std::result::Result<Result, AIError> {
    if response.get("object").and_then(Value::as_str) != Some("response.compaction") {
        return Err(invalid("Invalid compaction response"));
    }
    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Missing compaction output"))?;
    if !output
        .iter()
        .any(|item| item.get("type").and_then(Value::as_str) == Some("compaction"))
    {
        return Err(invalid("Missing compaction checkpoint"));
    }
    let mut replacement = vec![];
    for item in output {
        if let Some(item) = message(item, request)? {
            replacement.push(item);
        }
    }
    Ok(Result {
        replacement,
        usage: base::map_usage(response.get("usage"), &base::metadata_key(request)),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkpoint_and_usage_decode_with_native_window() {
        let request = LLMRequest::new(openai_responses::route().model("gpt-6").unwrap());
        let result=decode(&json!({"object":"response.compaction","usage":{"input_tokens":77,"output_tokens":5},
            "output":[{"type":"message","role":"developer","content":"old prompt"},
                {"type":"compaction","id":"c1","encrypted_content":"secret"},
                {"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}]}),&request).unwrap();
        assert_eq!(result.replacement.len(), 2);
        assert!(
            matches!(&result.replacement[0].content[0],ContentPart::Compaction(c) if c.encrypted.as_deref()==Some("secret"))
        );
        assert_eq!(result.usage.unwrap().input_tokens, Some(77));
    }
    #[test]
    fn rejects_invalid_compaction_response() {
        let request = LLMRequest::new(openai_responses::route().model("gpt-6").unwrap());
        for body in [
            json!({}),
            json!({"object":"response.compaction","output":[]}),
            json!({"object":"response.compaction","output":[{"type":"compaction"}]}),
        ] {
            assert!(decode(&body, &request).is_err());
        }
    }
    #[test]
    fn restricted_body_omits_generation_stream_control() {
        let mut req =
            LLMRequest::new(openai_responses::route().model("gpt-6").unwrap()).prompt("hi");
        req.messages
            .push(Message::effort(Some("high".into()), None));
        let body = body(&req).unwrap();
        assert!(body["input"].as_array().is_some());
        assert!(body.get("stream").is_none());
        assert!(body.get("max_output_tokens").is_none());
        validate_body(&body).unwrap();
        assert!(validate_body(&json!({"model":"x","input":[],"stream":true})).is_err());
    }
}
