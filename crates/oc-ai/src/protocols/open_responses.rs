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

mod body;
mod lower;
mod stream;
mod tools;

pub use body::{
    allowed_tool_choice, body_fields, lower_conversation, lower_conversation_with_updates,
    lower_generation, resolve_parallel_tool_calls,
};
pub use lower::ToolChangesFn;
use lower::*;
pub use tools::{lower_custom_tool, lower_tool, lower_tool_choice, lower_tools, named_tool};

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
