//! Anthropic Messages protocol and derivatives (`protocols/anthropic-messages.ts`,
//! `alibaba-messages.ts`, `zai-messages.ts`, `meta-messages.ts`, vertex messages body).

use super::lifecycle::Lifecycle;
use super::shared::{
    self, Breakpoints, THINKING_BINDING_BETA, ToolChoiceMode, claude_version, fit_thinking_budget,
    flatten_tool_request, match_tool_choice, supports_thinking_block_binding, tool_file_media,
    tool_result_text, unsupported_content, wrapped_system_update,
};
use super::tool_stream::{PendingTool, ToolStream};
use super::{Protocol, Step, StreamParser, decode_json_frame, route_label};
use crate::compile::{effort_update, resolve_effort_updates};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode, num};
use crate::route::framing::{Frame, Framing};
use crate::route::{Endpoint, Headers, Route};
use crate::types::*;
use base64::Engine;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

mod body;
mod lower;
mod options;
mod stream;
mod variants;

pub use body::{beta_prepare_headers, body_fields, merge_beta_header, required_betas};
use lower::*;
pub use lower::{scrub_tool_call_id, supports_effort_updates};
pub use options::decode_thinking;
use options::*;
pub use stream::Parser;
pub use variants::{
    AlibabaMessages, AnthropicMessages, MetaMessages, VERTEX_ANTHROPIC_VERSION, VertexMessages,
    ZaiMessages, alibaba_protocol, meta_protocol, protocol, route, vertex_protocol, zai_protocol,
};

const ADAPTER: &str = "anthropic-messages";
const NAME: &str = "Anthropic Messages";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
pub const PATH: &str = "/messages";
pub const DEFAULT_MAX_TOKENS: f64 = 32_000.0;
const MIN_THINKING_BUDGET: f64 = 1_024.0;
const DEFAULT_EFFORT: &str = "high";
const BREAKPOINT_CAP: u32 = 4;

pub const SSE_EVENTS: &[&str] = &[
    "message",
    "message_start",
    "message_delta",
    "message_stop",
    "content_block_start",
    "content_block_delta",
    "content_block_stop",
    "ping",
    "error",
];

pub fn framing() -> Framing {
    Framing::SseEvents(SSE_EVENTS.iter().map(|s| s.to_string()).collect())
}

/// Ordered body fields; `None` = JS `undefined` (key slot kept, omitted on encode).
pub type Fields = IndexMap<String, Option<Value>>;

/// Drop undefined fields.
pub fn finalize(fields: Fields) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    )
}

fn invalid(message: impl Into<String>) -> AIError {
    AIError::invalid_request(message)
}

fn options_error(field: &str) -> AIError {
    invalid(format!(
        "Invalid Anthropic Messages provider option `{field}`"
    ))
}

// ---------------------------------------------------------------------------------------------
// Provider options decoding
// ---------------------------------------------------------------------------------------------
