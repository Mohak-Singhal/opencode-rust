//! Open Responses baseline (`protocols/open-responses.ts`) plus the hosted-tool helper
//! (`utils/responses-hosted-tools.ts`). Provider variants live in `openai_responses` and
//! `responses_variants`.

use super::openai_freeform::{self as freeform, Custom};
use super::options::{self, ResponsesOptions};
use super::shared::{
    self, ToolChoiceMode, flatten_tool_request, match_tool_choice, prompt_cache_key,
    tool_file_media, tool_result_text, unsupported_content,
};
use super::{Protocol, StreamParser};
use crate::compile::effort_update;
use crate::error::AIError;
use crate::json::{Object, encode, num};
use crate::media::MediaKind;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Route};
use crate::types::*;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

mod stream;

pub use stream::{
    ResponsesParser, map_usage, map_usage_in, provider_failure, provider_failure_with_body,
    reorder_item,
};

pub const ADAPTER: &str = "open-responses";
pub const NAME: &str = "Open Responses";
pub const PATH: &str = "/responses";
const DEFAULT_EFFORT: &str = "medium";

pub type Fields = IndexMap<String, Option<Value>>;

pub fn finalize(fields: Fields) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    )
}

/// Remove the keys whose value is `null` (`optionalNullish`: an explicit `null` means absent).
fn drop_nulls(o: &mut Object, keys: &[&str]) {
    for key in keys {
        if o.get(*key).is_some_and(Value::is_null) {
            o.shift_remove(*key);
        }
    }
}

/// `lenient(Schema.Number)`: a malformed value decodes as absent.
fn drop_non_numbers(o: &mut Object, keys: &[&str]) {
    for key in keys {
        if o.get(*key).is_some_and(|v| !v.is_number()) {
            o.shift_remove(*key);
        }
    }
}

fn decode_stream_item(item: &mut Value) {
    if let Some(o) = item.as_object_mut() {
        drop_nulls(o, &["id", "call_id", "name", "namespace", "arguments"]);
    }
}

/// The decode half of the `OpenResponses.Event` schema: untyped frames become `ignored` (or `error`
/// when they carry one), `null` in the nullish fields reads as absent, and malformed usage token
/// counts are dropped. Shared by the SSE parser and the WebSocket channel.
pub fn decode_event(value: Value) -> Value {
    let mut value = shared::with_untyped_frame(value);
    let Some(o) = value.as_object_mut() else {
        return value;
    };
    drop_nulls(
        o,
        &[
            "delta",
            "arguments",
            "text",
            "output_index",
            "summary_index",
            "response",
        ],
    );
    if let Some(item) = o.get_mut("item") {
        decode_stream_item(item);
    }
    if let Some(r) = o.get_mut("response").and_then(Value::as_object_mut) {
        drop_nulls(r, &["id", "output"]);
        if let Some(d) = r
            .get_mut("incomplete_details")
            .and_then(Value::as_object_mut)
        {
            drop_nulls(d, &["reason"]);
        }
        if let Some(Value::Array(items)) = r.get_mut("output") {
            items.iter_mut().for_each(decode_stream_item);
        }
        if let Some(u) = r.get_mut("usage").and_then(Value::as_object_mut) {
            drop_non_numbers(u, &["input_tokens", "output_tokens", "total_tokens"]);
            if let Some(d) = u
                .get_mut("input_tokens_details")
                .and_then(Value::as_object_mut)
            {
                drop_non_numbers(d, &["cached_tokens", "cache_write_tokens"]);
            }
            if let Some(d) = u
                .get_mut("output_tokens_details")
                .and_then(Value::as_object_mut)
            {
                drop_non_numbers(d, &["reasoning_tokens"]);
            }
        }
    }
    value
}

/// Result extractor of a hosted tool item.
pub type HostedToolResultFn = fn(&str, &Value) -> Result<ToolResultValue, AIError>;
/// Lowering of a native tool definition into a hosted tool.
pub type NativeToolFn = fn(&Object) -> Result<Value, AIError>;

/// A provider-executed tool item handled on `response.output_item.done`.
#[derive(Clone)]
pub struct HostedTool {
    pub item_type: &'static str,
    pub name: &'static str,
    pub input: fn(&Value) -> Value,
    pub result: Option<HostedToolResultFn>,
}

/// Provider-specific lowering/raising hooks (`ProviderAdapter`).
#[derive(Clone)]
pub struct Adapter {
    pub id: &'static str,
    pub name: &'static str,
    /// Lower a `native` tool definition into a hosted tool.
    pub native_tool: Option<NativeToolFn>,
    /// Recognize a replayable hosted tool item.
    pub restore_hosted: Option<fn(&Value) -> bool>,
    pub hosted_tools: Vec<HostedTool>,
    /// OpenAI: handle `response.reasoning_text.delta`.
    pub reasoning_text_delta: bool,
    /// Meta: replay unseen completed output items and attach message annotations.
    pub meta: bool,
    /// Provider-specific media lowering, tried first (xAI sends video as `input_file`).
    pub lower_media: Option<fn(&MediaPart) -> Option<Value>>,
}

impl Adapter {
    pub fn base() -> Self {
        Self {
            id: ADAPTER,
            name: NAME,
            native_tool: None,
            restore_hosted: None,
            hosted_tools: vec![],
            reasoning_text_delta: false,
            meta: false,
            lower_media: None,
        }
    }
}

/// `metadataKey(model)`: `route.providerMetadataKey ?? "openresponses"`.
pub fn metadata_key(request: &LLMRequest) -> String {
    request
        .model
        .route
        .provider_metadata_key
        .clone()
        .unwrap_or_else(|| "openresponses".into())
}

// ---------------------------------------------------------------------------------------------
// Lowering
// ---------------------------------------------------------------------------------------------

pub fn lower_tool(protocol_name: &str, tool: &ToolDefinition) -> Result<Value, AIError> {
    if tool.native.is_some() {
        return Err(AIError::invalid_request(format!(
            "{protocol_name} does not support provider-native tool {}",
            tool.name
        )));
    }
    Ok(
        json!({"type": "function", "name": tool.name, "description": tool.description, "parameters": Value::Object(tool.input_schema.clone()), "strict": false}),
    )
}

/// `lowerCustomTool`: a freeform tool as a Responses custom tool.
pub fn lower_custom_tool(tool: &ToolDefinition, custom: &Custom) -> Value {
    let format = match freeform::grammar_for(custom) {
        Some(grammar) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("grammar"));
            o.extend(grammar);
            Value::Object(o)
        }
        None => json!({"type": "text"}),
    };
    json!({"type": "custom", "name": tool.name, "description": freeform::description(tool, custom), "format": format})
}

pub fn lower_tools(
    tools: &[ToolDefinition],
    adapter: &Adapter,
    custom: &IndexMap<String, Custom>,
) -> Result<Vec<Value>, AIError> {
    tools
        .iter()
        .map(|t| match (&t.native, adapter.native_tool) {
            (Some(native), Some(f)) => f(native),
            _ => match custom.get(&t.name) {
                Some(definition) => Ok(lower_custom_tool(t, definition)),
                None => lower_tool(adapter.name, t),
            },
        })
        .collect()
}

/// `namedTool`: a custom tool is chosen as `custom`, any other as `function`.
pub fn named_tool(name: &str, custom: &IndexMap<String, Custom>) -> Value {
    json!({"type": if custom.contains_key(name) { "custom" } else { "function" }, "name": name})
}

pub fn lower_tool_choice(
    protocol_name: &str,
    choice: &ToolChoice,
    custom: &IndexMap<String, Custom>,
) -> Result<Value, AIError> {
    Ok(match match_tool_choice(protocol_name, choice)? {
        ToolChoiceMode::Auto => json!("auto"),
        ToolChoiceMode::None => json!("none"),
        ToolChoiceMode::Required => json!("required"),
        ToolChoiceMode::Tool(name) => named_tool(&name, custom),
    })
}

fn item_id(pm: Option<&ProviderMetadata>, key: &str) -> Option<String> {
    let id = pm?.get(key)?.as_object()?.get("itemId")?.as_str()?;
    let sep = id.find('_')?;
    if sep > 0 && sep < id.len() - 1 {
        Some(id.to_string())
    } else {
        None
    }
}

fn message_phase(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Null) => Some(Value::Null),
        Some(Value::String(s)) if s == "commentary" || s == "final_answer" => {
            Some(Value::String(s.clone()))
        }
        _ => None,
    }
}

fn lower_media(
    part: &MediaPart,
    request: &LLMRequest,
    adapter: &Adapter,
) -> Result<Value, AIError> {
    if let Some(lowered) = adapter.lower_media.and_then(|hook| hook(part)) {
        return Ok(lowered);
    }
    let key = metadata_key(request);
    let detail = match part
        .provider_metadata
        .as_ref()
        .and_then(|pm| pm.get(&key))
        .and_then(|m| m.get("detail"))
    {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(AIError::invalid_request("Invalid image detail")),
    };
    let mime = part.media.media_type().to_lowercase();
    let url = part.media.url_value().map(String::from);
    let location = match &url {
        Some(u) => u.clone(),
        None => shared::require_inline_media(adapter.name, &part.media)?.data_url,
    };
    if part.media.kind() != MediaKind::Image {
        if part.media.kind() == MediaKind::Video {
            return Ok(json!({"type": "input_video", "video_url": location}));
        }
        let mut o = Object::new();
        o.insert("type".into(), json!("input_file"));
        if let Some(u) = url {
            o.insert("file_url".into(), json!(u));
            if let Some(d) = detail {
                o.insert("detail".into(), json!(d));
            }
            return Ok(Value::Object(o));
        }
        o.insert(
            "filename".into(),
            json!(
                part.filename
                    .clone()
                    .unwrap_or_else(|| if mime == "application/pdf" {
                        "document.pdf".into()
                    } else {
                        "file".into()
                    })
            ),
        );
        if let Some(d) = detail {
            o.insert("detail".into(), json!(d));
        }
        o.insert("file_data".into(), json!(location));
        return Ok(Value::Object(o));
    }
    let mut o = Object::new();
    o.insert("type".into(), json!("input_image"));
    o.insert("image_url".into(), json!(location));
    if let Some(d) = detail {
        o.insert("detail".into(), json!(d));
    }
    Ok(Value::Object(o))
}

fn lower_content_item(
    item: &ToolContent,
    request: &LLMRequest,
    adapter: &Adapter,
) -> Result<Value, AIError> {
    match item {
        ToolContent::Text { text } => Ok(json!({"type": "input_text", "text": text})),
        ToolContent::File { uri, mime, name } => lower_media(
            &tool_file_media(uri, mime, name.as_deref()),
            request,
            adapter,
        ),
    }
}

/// Built-in hosted item validation (`HostedToolItem` union).
fn is_builtin_hosted(value: &Value) -> bool {
    let Some(o) = value.as_object() else {
        return false;
    };
    let id_ok = o.get("id").map(Value::is_string).unwrap_or(false);
    let opt_str = |k: &str| o.get(k).map(Value::is_string).unwrap_or(true);
    let opt_null_obj = |k: &str| {
        o.get(k)
            .map(|v| v.is_object() || v.is_null())
            .unwrap_or(true)
    };
    if !id_ok || !opt_str("status") {
        return false;
    }
    match o.get("type").and_then(Value::as_str) {
        Some("web_search_call") => opt_null_obj("action"),
        Some("file_search_call") => {
            o.get("queries")
                .map(|q| {
                    q.as_array()
                        .map(|a| a.iter().all(Value::is_string))
                        .unwrap_or(false)
                })
                .unwrap_or(true)
                && o.get("results")
                    .map(|r| {
                        r.is_null()
                            || r.as_array()
                                .map(|a| a.iter().all(Value::is_object))
                                .unwrap_or(false)
                    })
                    .unwrap_or(true)
        }
        Some("code_interpreter_call") => {
            o.get("code")
                .map(|v| v.is_string() || v.is_null())
                .unwrap_or(true)
                && o.get("container_id")
                    .map(|v| v.is_string() || v.is_null())
                    .unwrap_or(true)
                && o.get("outputs")
                    .map(|r| {
                        r.is_null()
                            || r.as_array()
                                .map(|a| a.iter().all(Value::is_object))
                                .unwrap_or(false)
                    })
                    .unwrap_or(true)
        }
        Some("mcp_call") => {
            opt_str("server_label")
                && opt_str("name")
                && opt_str("arguments")
                && o.get("output")
                    .map(|v| v.is_string() || v.is_null())
                    .unwrap_or(true)
        }
        _ => false,
    }
}

/// Tool-change observer threaded through lowering.
pub type ToolChangesFn<'a> = dyn FnMut(&ToolChanges) -> Result<Vec<Value>, AIError> + 'a;

fn lower_messages(
    request: &LLMRequest,
    adapter: &Adapter,
    mut changes: Option<&mut ToolChangesFn<'_>>,
) -> Result<Vec<Value>, AIError> {
    let mut input: Vec<Value> = vec![];
    let key = metadata_key(request);
    let custom = freeform::tools(request);
    // A call replays as the type its tool is declared with now.
    let custom_tool = |name: &str, namespace: &Option<String>| {
        if namespace.is_none() {
            custom.get(name)
        } else {
            None
        }
    };
    for message in &request.messages {
        let metadata = match message
            .provider_metadata
            .as_ref()
            .and_then(|pm| pm.get(&key))
        {
            None => None,
            Some(Value::Object(o)) => {
                let valid = o.get("itemId").map(Value::is_string).unwrap_or(true)
                    && o.get("status").map(Value::is_string).unwrap_or(true)
                    && o.get("phase")
                        .map(|p| message_phase(Some(p)).is_some())
                        .unwrap_or(true);
                if !valid {
                    return Err(AIError::invalid_request(
                        "Invalid Open Responses message metadata",
                    ));
                }
                Some(o.clone())
            }
            Some(_) => {
                return Err(AIError::invalid_request(
                    "Invalid Open Responses message metadata",
                ));
            }
        };
        let meta_item = metadata
            .as_ref()
            .and_then(|m| m.get("itemId"))
            .and_then(Value::as_str)
            .map(String::from);
        match message.role {
            Role::System => {
                if let Some(update) = &message.tools {
                    if let Some(handler) = changes.as_mut() {
                        input.extend(handler(update)?);
                    }
                    if message.content.is_empty() {
                        continue;
                    }
                }
                if let Some(update) = effort_update(message) {
                    if input
                        .last()
                        .and_then(|l| l.get("type"))
                        .and_then(Value::as_str)
                        == Some("configuration_update")
                    {
                        input.pop();
                    }
                    input.push(json!({"type": "configuration_update", "reasoning": {"effort": update.effort.clone().unwrap_or_else(|| DEFAULT_EFFORT.into())}}));
                    continue;
                }
                let texts = shared::system_update_text(adapter.name, message)?;
                input.push(json!({"type": "message", "role": "developer", "content": shared::join_text(texts.iter().map(|t| t.text.as_str()))}));
            }
            Role::User => {
                let mut content = vec![];
                for part in &message.content {
                    match part {
                        ContentPart::Text(t) => {
                            content.push(json!({"type": "input_text", "text": t.text}))
                        }
                        ContentPart::Media(m) => content.push(lower_media(m, request, adapter)?),
                        _ => {
                            return Err(unsupported_content(
                                adapter.name,
                                Role::User,
                                &["text", "media"],
                            ));
                        }
                    }
                }
                if !content.is_empty() {
                    let mut o = Object::new();
                    o.insert("type".into(), json!("message"));
                    o.insert("role".into(), json!("user"));
                    o.insert("content".into(), Value::Array(content));
                    if let Some(id) = &meta_item {
                        o.insert("id".into(), json!(id));
                    }
                    if let Some(status) = metadata.as_ref().and_then(|m| m.get("status")) {
                        o.insert("status".into(), status.clone());
                    }
                    input.push(Value::Object(o));
                }
            }
            Role::Assistant => {
                let message_phase_value = metadata.as_ref().and_then(|m| m.get("phase")).cloned();
                let mut text_parts: Vec<&TextPart> = vec![];
                let mut reasoning_index: BTreeMap<String, usize> = BTreeMap::new();
                let mut hosted_ids: HashSet<String> = HashSet::new();
                let flush = |text_parts: &mut Vec<&TextPart>, input: &mut Vec<Value>| {
                    if text_parts.is_empty() {
                        return;
                    }
                    struct Group {
                        id: Option<String>,
                        phase: Option<Value>,
                        parts: Vec<String>,
                    }
                    let mut groups: Vec<Group> = vec![];
                    for part in text_parts.iter() {
                        let pm = part.provider_metadata.as_ref().and_then(|pm| pm.get(&key));
                        let id = item_id(part.provider_metadata.as_ref(), &key)
                            .or_else(|| meta_item.clone());
                        let part_phase = message_phase(pm.and_then(|m| m.get("phase")));
                        let phase = if part_phase.is_none() {
                            message_phase_value.clone()
                        } else {
                            part_phase
                        };
                        match groups.last_mut() {
                            Some(g) if g.id == id && g.phase == phase => {
                                g.parts.push(part.text.clone())
                            }
                            _ => groups.push(Group {
                                id,
                                phase,
                                parts: vec![part.text.clone()],
                            }),
                        }
                    }
                    for g in groups {
                        let mut o = Object::new();
                        o.insert("type".into(), json!("message"));
                        if let Some(id) = g.id {
                            o.insert("id".into(), json!(id));
                        }
                        o.insert("role".into(), json!("assistant"));
                        o.insert("status".into(), json!("completed"));
                        o.insert(
                            "content".into(),
                            Value::Array(
                                g.parts
                                    .iter()
                                    .map(|t| json!({"type": "output_text", "text": t}))
                                    .collect(),
                            ),
                        );
                        if let Some(p) = g.phase {
                            o.insert("phase".into(), p);
                        }
                        input.push(Value::Object(o));
                    }
                    text_parts.clear();
                };
                for part in &message.content {
                    match part {
                        ContentPart::Compaction(c) => {
                            flush(&mut text_parts, &mut input);
                            if c.provider != request.model.provider || c.encrypted.is_none() {
                                return Err(AIError::invalid_request(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            }
                            let mut o = Object::new();
                            o.insert("type".into(), json!("compaction"));
                            if let Some(id) = &c.id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert(
                                "encrypted_content".into(),
                                json!(c.encrypted.clone().unwrap()),
                            );
                            input.push(Value::Object(o));
                        }
                        ContentPart::Text(t) => text_parts.push(t),
                        ContentPart::Reasoning(r) => {
                            flush(&mut text_parts, &mut input);
                            let Some(meta) = r
                                .provider_metadata
                                .as_ref()
                                .and_then(|pm| pm.get(&key))
                                .and_then(Value::as_object)
                            else {
                                continue;
                            };
                            let id = item_id(r.provider_metadata.as_ref(), &key);
                            let encrypted = match meta.get("reasoningEncryptedContent") {
                                Some(Value::String(s)) => Some(Value::String(s.clone())),
                                Some(Value::Null) => Some(Value::Null),
                                _ => None,
                            };
                            let has_encrypted = encrypted
                                .as_ref()
                                .and_then(Value::as_str)
                                .map(|s| !s.is_empty())
                                .unwrap_or(false);
                            if r.text.is_empty() && !has_encrypted {
                                continue;
                            }
                            let summary: Vec<Value> = if r.text.is_empty() {
                                vec![]
                            } else {
                                vec![json!({"type": "summary_text", "text": r.text})]
                            };
                            if let Some(existing) =
                                id.as_ref().and_then(|i| reasoning_index.get(i)).copied()
                            {
                                let item = input[existing].as_object_mut().unwrap();
                                item.get_mut("summary")
                                    .unwrap()
                                    .as_array_mut()
                                    .unwrap()
                                    .extend(summary);
                                if let Some(Value::String(s)) = &encrypted {
                                    item.insert("encrypted_content".into(), json!(s));
                                }
                                continue;
                            }
                            let mut o = Object::new();
                            o.insert("type".into(), json!("reasoning"));
                            if let Some(id) = &id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert("summary".into(), Value::Array(summary));
                            if let Some(e) = encrypted {
                                o.insert("encrypted_content".into(), e);
                            }
                            if let Some(id) = id {
                                reasoning_index.insert(id, input.len());
                            }
                            input.push(Value::Object(o));
                        }
                        ContentPart::ToolCall(c) => {
                            flush(&mut text_parts, &mut input);
                            if c.provider_executed == Some(true) {
                                continue;
                            }
                            // The item id only survives when the call goes out as the type it arrived as.
                            let custom = custom_tool(&c.name, &c.namespace);
                            let id = if freeform::keeps_item_id(
                                c.provider_metadata.as_ref(),
                                &key,
                                custom.is_some(),
                            ) {
                                item_id(c.provider_metadata.as_ref(), &key)
                            } else {
                                None
                            };
                            let mut o = Object::new();
                            if let Some(custom) = custom {
                                o.insert("type".into(), json!("custom_tool_call"));
                                if let Some(id) = id {
                                    o.insert("id".into(), json!(id));
                                }
                                o.insert("call_id".into(), json!(c.id));
                                o.insert("name".into(), json!(c.name));
                                let header = c
                                    .provider_metadata
                                    .as_ref()
                                    .and_then(|pm| pm.get(&key))
                                    .and_then(|v| v.get("header"))
                                    .and_then(Value::as_str);
                                o.insert(
                                    "input".into(),
                                    json!(freeform::to_raw_with_header(custom, &c.input, header)),
                                );
                                o.insert("status".into(), json!("completed"));
                                input.push(Value::Object(o));
                                continue;
                            }
                            o.insert("type".into(), json!("function_call"));
                            if let Some(id) = id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert("call_id".into(), json!(c.id));
                            o.insert("name".into(), json!(c.name));
                            if let Some(ns) = &c.namespace {
                                o.insert("namespace".into(), json!(ns));
                            }
                            let input_value = if c.input.is_null() {
                                json!({})
                            } else {
                                c.input.clone()
                            };
                            o.insert("arguments".into(), json!(encode(&input_value)));
                            // Responses replays prior function calls as completed input items.
                            o.insert("status".into(), json!("completed"));
                            input.push(Value::Object(o));
                        }
                        ContentPart::ToolResult(r) if r.provider_executed == Some(true) => {
                            flush(&mut text_parts, &mut input);
                            let id = item_id(r.provider_metadata.as_ref(), &key);
                            let hosted = match &r.result {
                                ToolResultValue::Json(v)
                                    if is_builtin_hosted(v)
                                        || adapter
                                            .restore_hosted
                                            .map(|f| f(v))
                                            .unwrap_or(false) =>
                                {
                                    Some(v)
                                }
                                _ => None,
                            };
                            if let (Some(id), Some(h)) = (&id, hosted)
                                && h.get("id").and_then(Value::as_str) == Some(id.as_str())
                            {
                                if hosted_ids.insert(id.clone()) {
                                    input.push(h.clone());
                                }
                                continue;
                            }
                            let content: Vec<ToolContent> = match &r.result {
                                ToolResultValue::Content(items) => items.clone(),
                                other => vec![ToolContent::Text {
                                    text: tool_result_text(other),
                                }],
                            };
                            let lowered: Result<Vec<Value>, AIError> = content
                                .iter()
                                .map(|i| lower_content_item(i, request, adapter))
                                .collect();
                            input.push(
                                json!({"type": "message", "role": "user", "content": lowered?}),
                            );
                        }
                        ContentPart::Media(m) => {
                            flush(&mut text_parts, &mut input);
                            input.push(json!({"type": "message", "role": "user", "content": [lower_media(m, request, adapter)?]}));
                        }
                        _ => {
                            return Err(unsupported_content(
                                adapter.name,
                                Role::Assistant,
                                &["text", "reasoning", "tool-call", "tool-result", "media"],
                            ));
                        }
                    }
                }
                flush(&mut text_parts, &mut input);
            }
            Role::Tool => {
                for part in &message.content {
                    let ContentPart::ToolResult(r) = part else {
                        return Err(unsupported_content(
                            adapter.name,
                            Role::Tool,
                            &["tool-result"],
                        ));
                    };
                    let output = match &r.result {
                        ToolResultValue::Content(items) => Value::Array(
                            items
                                .iter()
                                .map(|i| lower_content_item(i, request, adapter))
                                .collect::<Result<Vec<_>, _>>()?,
                        ),
                        other => json!(tool_result_text(other)),
                    };
                    let kind = if custom_tool(&r.name, &r.namespace).is_some() {
                        "custom_tool_call_output"
                    } else {
                        "function_call_output"
                    };
                    input.push(json!({"type": kind, "call_id": r.id, "output": output}));
                }
            }
        }
    }
    Ok(input)
}

/// `lowerConversation`: `model` and `input`. The system prompt leads `input` as a developer message (2.3.2):
/// GPT-6.2 models never cache top-level `instructions`.
pub fn lower_conversation(request: &LLMRequest, adapter: &Adapter) -> Result<Fields, AIError> {
    lower_conversation_with_updates(request, adapter, None)
}

pub fn lower_conversation_with_updates(
    request: &LLMRequest,
    adapter: &Adapter,
    changes: Option<&mut ToolChangesFn<'_>>,
) -> Result<Fields, AIError> {
    let system = shared::join_text(request.system.iter().map(|p| p.text.as_str()));
    let mut input = Vec::new();
    if !system.is_empty() {
        input.push(json!({"type": "message", "role": "developer", "content": system}));
    }
    input.extend(lower_messages(request, adapter, changes)?);
    let mut f = Fields::new();
    f.insert("model".into(), Some(json!(request.model.id)));
    f.insert("input".into(), Some(Value::Array(input)));
    Ok(f)
}

pub fn resolve_parallel_tool_calls(
    request: &LLMRequest,
    options: &ResponsesOptions,
) -> Option<bool> {
    options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(|c| c.disable_parallel_tool_use)
            .map(|d| !d)
    })
}

/// `lowerGeneration`.
pub fn lower_generation(request: &LLMRequest, options: &ResponsesOptions, f: &mut Fields) {
    let generation = request.generation_options();
    let cache_key = prompt_cache_key(request);
    let parallel = resolve_parallel_tool_calls(request, &options::resolve(request));
    f.insert("stream".into(), Some(json!(true)));
    f.insert("max_output_tokens".into(), generation.max_tokens.map(num));
    f.insert("temperature".into(), generation.temperature.map(num));
    f.insert("top_p".into(), generation.top_p.map(num));
    f.insert(
        "presence_penalty".into(),
        generation.presence_penalty.map(num),
    );
    f.insert(
        "frequency_penalty".into(),
        generation.frequency_penalty.map(num),
    );
    if let Some(store) = options.store {
        f.insert("store".into(), Some(json!(store)));
    }
    if let Some(m) = &options.metadata {
        f.insert("metadata".into(), Some(Value::Object(m.clone())));
    }
    if let Some(s) = options.safety_identifier.as_ref().filter(|s| !s.is_empty()) {
        f.insert("safety_identifier".into(), Some(json!(s)));
    }
    if let Some(Some(o)) = options.include_obfuscation {
        f.insert(
            "stream_options".into(),
            Some(json!({"include_obfuscation": o})),
        );
    }
    if let Some(t) = options.top_logprobs {
        f.insert("top_logprobs".into(), Some(json!(t)));
    }
    if let Some(k) = cache_key.filter(|k| !k.is_empty()) {
        f.insert("prompt_cache_key".into(), Some(json!(k)));
    }
    if let Some(i) = &options.include {
        f.insert("include".into(), Some(Value::Array(i.clone())));
    }
    let effort = options.reasoning_effort.clone().filter(|e| !e.is_empty());
    let summary = options.reasoning_summary.clone().filter(|e| !e.is_empty());
    if effort.is_some() || summary.is_some() {
        let mut r = Object::new();
        if let Some(e) = effort {
            r.insert("effort".into(), json!(e));
        }
        if let Some(s) = summary {
            r.insert("summary".into(), json!(s));
        }
        f.insert("reasoning".into(), Some(Value::Object(r)));
    }
    if let Some(v) = options.text_verbosity.as_ref().filter(|s| !s.is_empty()) {
        f.insert("text".into(), Some(json!({"verbosity": v})));
    }
    if let Some(s) = options.service_tier.as_ref().filter(|s| !s.is_empty()) {
        f.insert("service_tier".into(), Some(json!(s)));
    }
    if let Some(m) = options.max_tool_calls {
        f.insert("max_tool_calls".into(), Some(json!(m)));
    }
    if let Some(p) = parallel {
        f.insert("parallel_tool_calls".into(), Some(json!(p)));
    }
    if let Some(t) = options.truncation.as_ref().filter(|s| !s.is_empty()) {
        f.insert("truncation".into(), Some(json!(t)));
    }
}

pub fn allowed_tool_choice(
    options: &ResponsesOptions,
    custom: &IndexMap<String, Custom>,
) -> Option<Value> {
    let allowed = options.allowed_tools.as_ref()?;
    Some(json!({
        "type": "allowed_tools",
        "mode": allowed.mode,
        "tools": allowed.tool_names.iter().map(|n| named_tool(n, custom)).collect::<Vec<_>>(),
    }))
}

/// `fromRequestWithAdapter`.
pub fn body_fields(request: &LLMRequest, adapter: &Adapter) -> Result<Fields, AIError> {
    // Upstream `Protocol.make` flattens tool namespaces once before `body.from` for protocols without native ones.
    let flat_request = shared::flatten_request(request);
    let request = &flat_request;
    let (tools, projected) = flatten_tool_request(request);
    let mut f = lower_conversation(&projected, adapter)?;
    let options = options::resolve(request);
    let custom = freeform::tools(request);
    lower_generation(request, &options, &mut f);
    f.insert(
        "tools".into(),
        if tools.is_empty() {
            None
        } else {
            Some(Value::Array(lower_tools(&tools, adapter, &custom)?))
        },
    );
    let choice = match allowed_tool_choice(&options, &custom) {
        Some(c) => Some(c),
        None => request
            .tool_choice
            .as_ref()
            .map(|c| lower_tool_choice(adapter.name, c, &custom))
            .transpose()?,
    };
    f.insert("tool_choice".into(), choice);
    Ok(f)
}

// ---------------------------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------------------------

pub struct OpenResponses {
    pub adapter: Adapter,
}

impl Protocol for OpenResponses {
    fn id(&self) -> &str {
        self.adapter.id
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        Ok(finalize(body_fields(request, &self.adapter)?))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(ResponsesParser::new(request, &self.adapter))
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(OpenResponses {
        adapter: Adapter::base(),
    })
}

pub fn protocol_with(adapter: Adapter) -> Arc<dyn Protocol> {
    Arc::new(OpenResponses { adapter })
}

fn default_responses_options() -> Object {
    let mut po = Object::new();
    po.insert("store".into(), json!(false));
    po.insert("include".into(), json!(["reasoning.encrypted_content"]));
    po
}

/// `openai-compatible-responses` route (no baseURL; metadata key `openresponses`, re-keyed on provider change).
pub fn compatible_route() -> Route {
    Route::new(
        "openai-compatible-responses",
        protocol(),
        Endpoint::new(None, PATH),
        Framing::Sse,
    )
    .metadata_key("openresponses")
    .with_provider_options(default_responses_options())
}

/// Default responses provider options `{store:false, include:["reasoning.encrypted_content"]}`.
pub fn default_options() -> Object {
    default_responses_options()
}

#[cfg(test)]
mod tests;
