//! Google Interactions protocol (`protocols/google-interactions.ts`, `providers/google-vertex-interactions.ts`).

use super::lifecycle::Lifecycle;
use super::shared::{
    self, ToolChoiceMode, flatten_tool_request, match_tool_choice, tool_result_text,
    unsupported_content, wrapped_system_update,
};
use super::tool_stream::{PendingTool, StreamKey, ToolStream};
use super::{Protocol, Step, StreamParser, decode_json_frame, route_label};
use crate::error::{AIError, ProviderFailure, classify_provider_failure, provider_error_message};
use crate::json::{Object, encode, num};
use crate::media::{MediaAsset, MediaKind, MediaSource};
use crate::route::framing::{Frame, Framing};
use crate::route::{Endpoint, Headers, Route};
use crate::types::*;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

mod checkpoint;
mod lower;
mod stream;

pub use checkpoint::{Checkpoint, continuation_body};
pub use lower::body;
use stream::*;

pub const ADAPTER: &str = "google-interactions";
/// The status of an interaction that continues in another request.
pub const CONTINUATION: &str = "requires_continuation";
/// Reconnects at one checkpoint before giving up. Matches Google's GenAI SDKs (Python, JS, and Go).
pub const MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS: u32 = 3;
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

// https://aistudio.google.com/docs/document-processing#office-documents
const OFFICE_DOCUMENT_MIME_TYPES: [&str; 10] = [
    "application/msword",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
    "application/vnd.oasis.opendocument.text",
    "application/vnd.ms-powerpoint",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.oasis.opendocument.presentation",
    "application/vnd.ms-excel",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.oasis.opendocument.spreadsheet",
];

pub(crate) fn media_content(asset: &MediaAsset) -> Result<Value, AIError> {
    let media_type = asset.media_type();
    let kind = asset.kind();
    let kind_name = match kind {
        MediaKind::Image => "image",
        MediaKind::Audio => "audio",
        MediaKind::Video => "video",
        _ if media_type == "application/pdf"
            || media_type == "text/csv"
            || OFFICE_DOCUMENT_MIME_TYPES.contains(&media_type.as_str()) =>
        {
            "document"
        }
        _ => {
            return Err(AIError::invalid_request(format!(
                "Google Interactions does not support {media_type} document input"
            )));
        }
    };
    if let Some(url) = super::gemini::http_video_url(asset) {
        return Ok(json!({"type": kind_name, "uri": url, "mime_type": media_type}));
    }
    if let MediaSource::Ref { provider, id, .. } = &asset.source
        && provider == "google"
    {
        return Ok(json!({"type": kind_name, "uri": id, "mime_type": media_type}));
    }
    let inline = shared::require_inline_media("Google Interactions", asset)?;
    Ok(json!({"type": kind_name, "data": inline.base64, "mime_type": inline.mime}))
}

pub struct GoogleInteractions;

impl Protocol for GoogleInteractions {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        body(request)
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser {
            label: route_label(request),
            key: request.metadata_key(),
            lifecycle: Lifecycle::new(),
            hop: 0,
            has_tool_calls: false,
            usage: None,
            continued_usage: vec![],
            steps: BTreeMap::new(),
            tools: ToolStream::new(ADAPTER),
        })
    }
    fn sanitizer(&self) -> Option<&'static str> {
        Some("gemini")
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(GoogleInteractions)
}

pub fn route() -> Route {
    Route::new(
        ADAPTER,
        protocol(),
        Endpoint::new(Some(DEFAULT_BASE_URL), "/interactions"),
        Framing::Sse,
    )
    .initial_provider("google", Some("google"))
    .interactions_continuation()
}

/// `google-vertex-interactions` route (base URL configured by the factory).
pub fn vertex_route() -> Route {
    let mut endpoint = Endpoint::new(None, "/interactions");
    endpoint.query.insert("alt".into(), "sse".into());
    Route::new(
        "google-vertex-interactions",
        protocol(),
        endpoint,
        Framing::Sse,
    )
    .initial_provider("google-vertex", Some("vertex"))
    .interactions_continuation()
    .headers_fn(|request| {
        let mut h = Headers::new();
        if let Some(tier) = request.po_str("serviceTier") {
            h.insert("x-vertex-ai-llm-shared-request-type".into(), tier.into());
        }
        h
    })
}

/// Vertex interactions base URL.
pub fn vertex_base_url(
    location: &str,
    project: Option<String>,
    api_key: bool,
) -> Result<String, crate::error::ProviderConfigurationError> {
    let host = super::gemini::vertex_host(location);
    if api_key {
        return Ok(format!("https://{host}/v1beta1/locations/{location}"));
    }
    Ok(format!(
        "https://{host}/v1beta1/projects/{}/locations/{location}",
        super::gemini::require_project(project)?
    ))
}
