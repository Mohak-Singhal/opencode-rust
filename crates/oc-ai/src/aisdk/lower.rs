//! Request lowering to `LanguageModelV3CallOptions` (`callOptions`, `prompt`) and the bridge [`Protocol`].

use crate::error::AIError;
use crate::json::{Object, encode, num};
use crate::media::{MediaAsset, MediaSource};
use crate::protocols::shared::{
    flatten_tool_request, tool_file_media, unsupported_content, wrap_system_update,
};
use crate::protocols::{Protocol, Step, StreamParser};
use crate::route::framing::Frame;
use crate::types::{
    ContentPart, LLMRequest, Message, ProviderMetadata, Role, ToolChoiceType, ToolContent,
    ToolDefinition, ToolResultPart, ToolResultValue,
};
use base64::Engine;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};

pub(super) struct AiSdkProtocol {
    pub(super) package: String,
    pub(super) model_id: String,
    pub(super) option_key: String,
}

struct NoParser;

impl StreamParser for NoParser {
    fn step(&mut self, _frame: &Frame) -> Result<Step, AIError> {
        Ok(Step::default())
    }
}

impl Protocol for AiSdkProtocol {
    fn id(&self) -> &str {
        "ai-sdk"
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        call_options(request, &self.package, &self.model_id, &self.option_key)
    }
    fn parser(&self, _request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(NoParser)
    }
    /// AI SDK providers convert tool schemas themselves, so model-family sanitizers stay off.
    fn sanitizer(&self) -> Option<&'static str> {
        Some("none")
    }
}

fn put(out: &mut Object, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        out.insert(key.into(), value);
    }
}

/// `callOptions(request, packageName, modelID, optionKey)`.
pub fn call_options(
    request: &LLMRequest,
    package: &str,
    model_id: &str,
    option_key: &str,
) -> Result<Value, AIError> {
    let (tools, flattened) = flatten_tool_request(request);
    let generation = request.generation.clone().unwrap_or_default();
    let mut out = Object::new();
    out.insert("prompt".into(), Value::Array(prompt(&flattened)?));
    put(&mut out, "maxOutputTokens", generation.max_tokens.map(num));
    put(&mut out, "temperature", generation.temperature.map(num));
    put(
        &mut out,
        "stopSequences",
        generation.stop.clone().map(|s| json!(s)),
    );
    put(&mut out, "topP", generation.top_p.map(num));
    put(&mut out, "topK", generation.top_k.map(num));
    put(
        &mut out,
        "presencePenalty",
        generation.presence_penalty.map(num),
    );
    put(
        &mut out,
        "frequencyPenalty",
        generation.frequency_penalty.map(num),
    );
    put(&mut out, "seed", generation.seed.map(num));
    out.insert(
        "tools".into(),
        Value::Array(tools.iter().map(tool).collect()),
    );
    put(&mut out, "toolChoice", tool_choice(&flattened));
    put(
        &mut out,
        "headers",
        request
            .http
            .as_ref()
            .and_then(|h| h.headers.as_ref())
            .map(|h| json!(h)),
    );
    put(
        &mut out,
        "providerOptions",
        request_provider_options(
            request.provider_options.as_ref(),
            package,
            model_id,
            option_key,
        ),
    );
    Ok(Value::Object(out))
}

fn tool(input: &ToolDefinition) -> Value {
    json!({ "type": "function", "name": input.name, "description": input.description, "inputSchema": input.input_schema })
}

fn tool_choice(request: &LLMRequest) -> Option<Value> {
    let choice = request.tool_choice.as_ref()?;
    match choice.kind {
        ToolChoiceType::Tool => choice
            .name
            .as_ref()
            .map(|name| json!({ "type": "tool", "toolName": name })),
        ToolChoiceType::Auto => Some(json!({ "type": "auto" })),
        ToolChoiceType::None => Some(json!({ "type": "none" })),
        ToolChoiceType::Required => Some(json!({ "type": "required" })),
    }
}

/// `prompt(request)`.
pub fn prompt(request: &LLMRequest) -> Result<Vec<Value>, AIError> {
    let system = request
        .system
        .iter()
        .map(|p| p.text.as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut pending: Vec<Value> = vec![];
    let mut messages: Vec<Value> = vec![];
    for (index, input) in request.messages.iter().enumerate() {
        if input.role != Role::Tool {
            messages.extend(message(input)?);
            continue;
        }
        let (lowered, media) = tool_message(input)?;
        pending.extend(media);
        let next_is_tool = request
            .messages
            .get(index + 1)
            .is_some_and(|m| m.role == Role::Tool);
        messages.extend(lowered);
        if next_is_tool || pending.is_empty() {
            continue;
        }
        let mut content =
            vec![json!({ "type": "text", "text": "Attached media from tool result:" })];
        content.append(&mut pending);
        messages.push(json!({ "role": "user", "content": content }));
    }
    if system.is_empty() {
        return Ok(messages);
    }
    let mut out = vec![json!({ "role": "system", "content": system })];
    out.extend(messages);
    Ok(out)
}

fn message(input: &Message) -> Result<Vec<Value>, AIError> {
    Ok(match input.role {
        Role::System => {
            // A chronological instruction update: opaque AI SDK providers do not uniformly allow the system
            // role after conversation history, so it becomes wrapped user text.
            let texts: Vec<&str> = input
                .content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect();
            vec![
                json!({ "role": "user", "content": [{ "type": "text", "text": wrap_system_update(&texts) }] }),
            ]
        }
        Role::User => {
            let mut content = vec![];
            for part in &input.content {
                content.extend(user_part(part)?);
            }
            vec![json!({ "role": "user", "content": content })]
        }
        Role::Assistant => {
            let mut content = vec![];
            for part in &input.content {
                content.extend(assistant_part(part)?);
            }
            vec![json!({ "role": "assistant", "content": content })]
        }
        Role::Tool => tool_message(input)?.0,
    })
}

fn tool_message(input: &Message) -> Result<(Vec<Value>, Vec<Value>), AIError> {
    let mut media = vec![];
    let mut content = vec![];
    for part in &input.content {
        let ContentPart::ToolResult(result) = part else {
            continue;
        };
        let ToolResultValue::Content(items) = &result.result else {
            content.extend(tool_result_part(result));
            continue;
        };
        let mut kept = vec![];
        for item in items {
            match item {
                ToolContent::File { uri, mime, name }
                    if ["image/", "audio/", "video/"]
                        .iter()
                        .any(|p| mime.starts_with(p))
                        || mime == "application/pdf" =>
                {
                    let lifted = tool_file_media(uri, mime, name.as_deref());
                    let mut file = Object::new();
                    file.insert("type".into(), json!("file"));
                    file.insert("mediaType".into(), json!(mime));
                    file.insert("data".into(), file_data(&lifted.media)?);
                    put(&mut file, "filename", name.clone().map(Value::String));
                    media.push(Value::Object(file));
                }
                other => kept.push(other.clone()),
            }
        }
        let mut lowered = result.clone();
        lowered.result = if kept.is_empty() {
            ToolResultValue::text("Media attached in the following user message.")
        } else {
            ToolResultValue::Content(kept)
        };
        content.extend(tool_result_part(&lowered));
    }
    let messages = if content.is_empty() {
        vec![]
    } else {
        vec![json!({ "role": "tool", "content": content })]
    };
    Ok((messages, media))
}

fn media_file(media: &MediaAsset, filename: Option<&String>) -> Result<Value, AIError> {
    let mut file = Object::new();
    file.insert("type".into(), json!("file"));
    file.insert("mediaType".into(), json!(media_type(media)));
    file.insert("data".into(), file_data(media)?);
    put(&mut file, "filename", filename.cloned().map(Value::String));
    Ok(Value::Object(file))
}

fn media_type(media: &MediaAsset) -> Option<String> {
    match &media.source {
        MediaSource::Bytes { media_type, .. } | MediaSource::Base64 { media_type, .. } => {
            Some(media_type.clone())
        }
        MediaSource::Url { media_type, .. } | MediaSource::Ref { media_type, .. } => {
            media_type.clone()
        }
    }
}

fn user_part(part: &ContentPart) -> Result<Vec<Value>, AIError> {
    Ok(match part {
        ContentPart::Text(t) => vec![json!({ "type": "text", "text": t.text })],
        ContentPart::Media(m) => vec![media_file(&m.media, m.filename.as_ref())?],
        _ => vec![],
    })
}

fn with_provider_options(mut value: Object, metadata: Option<&ProviderMetadata>) -> Value {
    put(
        &mut value,
        "providerOptions",
        metadata.map(|m| Value::Object(m.clone())),
    );
    Value::Object(value)
}

fn assistant_part(part: &ContentPart) -> Result<Vec<Value>, AIError> {
    Ok(match part {
        ContentPart::Compaction(c) => {
            return Err(AIError::unsupported(
                "compaction-replay",
                "AI SDK routes cannot replay native provider compaction state",
                Some(&c.provider),
                None,
            ));
        }
        ContentPart::Text(t) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("text"));
            o.insert("text".into(), json!(t.text));
            vec![with_provider_options(o, t.provider_metadata.as_ref())]
        }
        ContentPart::Media(m) => vec![media_file(&m.media, m.filename.as_ref())?],
        ContentPart::Reasoning(r) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("reasoning"));
            o.insert("text".into(), json!(r.text));
            vec![with_provider_options(o, r.provider_metadata.as_ref())]
        }
        ContentPart::ToolCall(call) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("tool-call"));
            o.insert("toolCallId".into(), json!(call.id));
            o.insert("toolName".into(), json!(call.name));
            o.insert("input".into(), call.input.clone());
            put(
                &mut o,
                "providerExecuted",
                call.provider_executed.map(Value::Bool),
            );
            vec![with_provider_options(o, call.provider_metadata.as_ref())]
        }
        ContentPart::ToolResult(result) => tool_result_part(result),
        ContentPart::Effort(_) => {
            return Err(unsupported_content(
                "AI SDK",
                Role::Assistant,
                &["text", "media", "reasoning", "tool-call", "tool-result"],
            ));
        }
    })
}

/// `fileData(media)`.
fn file_data(media: &MediaAsset) -> Result<Value, AIError> {
    match &media.source {
        MediaSource::Bytes { data, .. } => {
            Ok(json!({ "$bytes": base64::engine::general_purpose::STANDARD.encode(data) }))
        }
        MediaSource::Base64 { data, .. } => Ok(Value::String(data.clone())),
        MediaSource::Url { url, .. } => Ok(json!({ "$url": url })),
        MediaSource::Ref { provider, .. } => Err(AIError::unsupported(
            "media-ref",
            "AI SDK routes cannot forward provider media references",
            Some(provider),
            None,
        )),
    }
}

fn tool_result_part(part: &ToolResultPart) -> Vec<Value> {
    let mut o = Object::new();
    o.insert("type".into(), json!("tool-result"));
    o.insert("toolCallId".into(), json!(part.id));
    o.insert("toolName".into(), json!(part.name));
    o.insert("output".into(), tool_output(&part.result));
    vec![with_provider_options(o, part.provider_metadata.as_ref())]
}

static DATA_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)^data:[^;,]+(?:;[^,]*)*;base64,(.*)$")
        .expect("constant regex pattern is valid")
});

/// `messageValue`.
fn message_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => encode(other),
    }
}

fn tool_output(result: &ToolResultValue) -> Value {
    match result {
        ToolResultValue::Text(v) | ToolResultValue::Error(v) => {
            json!({ "type": "text", "value": message_value(v) })
        }
        ToolResultValue::Json(v) => json!({ "type": "json", "value": v }),
        ToolResultValue::Content(items) => {
            let value: Vec<Value> = items
                .iter()
                .map(|item| match item {
                    ToolContent::Text { text } => json!({ "type": "text", "text": text }),
                    ToolContent::File { uri, mime, name } => {
                        let image = mime.to_lowercase().starts_with("image/");
                        match DATA_URL
                            .captures(uri)
                            .and_then(|c| c.get(1))
                            .map(|m| m.as_str().to_string())
                        {
                            Some(data) if image => {
                                json!({ "type": "image-data", "data": data, "mediaType": mime })
                            }
                            Some(data) => {
                                let mut o = Object::new();
                                o.insert("type".into(), json!("file-data"));
                                o.insert("data".into(), json!(data));
                                o.insert("mediaType".into(), json!(mime));
                                put(&mut o, "filename", name.clone().map(Value::String));
                                Value::Object(o)
                            }
                            None if image => json!({ "type": "image-url", "url": uri }),
                            None => json!({ "type": "file-url", "url": uri }),
                        }
                    }
                })
                .collect();
            json!({ "type": "content", "value": value })
        }
    }
}

/// `gatewayProviderOptions(modelID, settings)`.
fn gateway_provider_options(model_id: &str, settings: &Object) -> Option<Value> {
    let gateway = settings.get("gateway").and_then(Value::as_object).cloned();
    let model: Object = settings
        .iter()
        .filter(|(k, _)| k.as_str() != "gateway")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if model.is_empty() {
        return gateway.map(|g| json!({ "gateway": g }));
    }
    let prefix = model_id
        .find('/')
        .filter(|i| *i > 0)
        .map(|i| &model_id[..i]);
    if let Some(prefix) = prefix {
        let mut out = Object::new();
        if let Some(g) = gateway {
            out.insert("gateway".into(), Value::Object(g));
        }
        out.insert(
            if prefix == "amazon" {
                "bedrock".into()
            } else {
                prefix.to_string()
            },
            Value::Object(model),
        );
        return Some(Value::Object(out));
    }
    if let Some(mut g) = gateway {
        for (k, v) in model {
            g.insert(k, v);
        }
        return Some(json!({ "gateway": g }));
    }
    Some(json!({ "gateway": model }))
}

/// `requestProviderOptions`.
fn request_provider_options(
    input: Option<&Object>,
    package: &str,
    model_id: &str,
    option_key: &str,
) -> Option<Value> {
    let options = input?;
    if package == "@ai-sdk/gateway" {
        return gateway_provider_options(model_id, options);
    }
    if package == "@ai-sdk/azure" {
        return Some(json!({ "openai": options, "azure": options }));
    }
    let mut out = Object::new();
    out.insert(option_key.to_string(), Value::Object(options.clone()));
    Some(Value::Object(out))
}
