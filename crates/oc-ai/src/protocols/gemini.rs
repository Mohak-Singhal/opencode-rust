//! Gemini generateContent protocol (`protocols/gemini.ts`, `utils/gemini-generate-content.ts`) and the
//! Google / Vertex Gemini routes (`providers/google.ts`, `google-vertex.ts`, `google-vertex-shared.ts`).

pub mod adc;

use super::lifecycle::Lifecycle;
use super::shared::{
    self, ToolChoiceMode, fit_thinking_budget, flatten_tool_request, match_tool_choice,
    tool_file_media, tool_result_text, unsupported_content, wrapped_system_update,
};
use super::{Protocol, Step, StreamParser, decode_json_frame, route_label};
use crate::error::{
    AIError, ProviderConfigurationError, ProviderFailure, classify_provider_failure,
};
use crate::json::{Object, encode, num};
use crate::media::{MediaAsset, MediaSource};
use crate::route::framing::{Frame, Framing};
use crate::route::{Endpoint, Headers, Route};
use crate::types::*;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

mod lower;
mod stream;
mod vertex;

pub use lower::{body_fields, safety_settings};
pub use stream::GeminiParser;
pub use vertex::{
    require_project, vertex_api_key, vertex_gemini_base_url, vertex_host, vertex_location,
    vertex_oauth, vertex_project, vertex_route,
};

pub const ADAPTER: &str = "gemini";
const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";
const MIN_THINKING_BUDGET: f64 = 512.0;
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

pub type Fields = IndexMap<String, Option<Value>>;

pub fn finalize(fields: Fields) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    )
}

static GEMINI_25: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)gemini-2[.-]5(?:[.-]|$)").unwrap());
static GEMINI_MAJOR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^gemini(?:-live)?-(\d+)").unwrap());

pub fn routes_legacy_tool_media(model: &str) -> bool {
    GEMINI_25.is_match(model)
}

pub fn omits_function_call_ids(model: &str) -> bool {
    GEMINI_MAJOR
        .captures(model)
        .and_then(|c| c[1].parse::<u32>().ok())
        .map(|m| m < 3)
        .unwrap_or(false)
}

const CONTENT_FILTER_REASONS: &[&str] = &[
    "IMAGE_SAFETY",
    "RECITATION",
    "SAFETY",
    "BLOCKLIST",
    "PROHIBITED_CONTENT",
    "SPII",
    "MODEL_ARMOR",
    "IMAGE_PROHIBITED_CONTENT",
    "IMAGE_RECITATION",
    "LANGUAGE",
];

pub fn content_filtered(reason: &str) -> bool {
    CONTENT_FILTER_REASONS.contains(&reason)
}

/// An `http(s)` URL of a video asset, which Gemini fetches itself (`fileData`).
pub fn http_video_url(asset: &MediaAsset) -> Option<&str> {
    match &asset.source {
        MediaSource::Url { url, .. }
            if asset.kind() == crate::media::MediaKind::Video
                && (url
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                    || url
                        .get(..8)
                        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))) =>
        {
            Some(url)
        }
        _ => None,
    }
}

/// `GeminiGenerateContent.toolMedia`: a tool-result `video/*` file with a `gs://` URI is a Google file ref.
pub fn tool_media(uri: &str, mime: &str, name: Option<&str>) -> MediaAsset {
    if mime.starts_with("video/") && uri.starts_with("gs://") {
        return MediaAsset::reference("google", uri, Some(mime.to_string()));
    }
    *tool_file_media(uri, mime, name).media
}

/// `GeminiGenerateContent.mediaPart`: Google file refs and `http(s)` video URLs → `fileData`, else inline data.
pub fn media_part(route: &str, asset: &MediaAsset) -> Result<Value, AIError> {
    if let Some(url) = http_video_url(asset) {
        return Ok(json!({"fileData": {"mimeType": asset.media_type(), "fileUri": url}}));
    }
    if let MediaSource::Ref { provider, id, .. } = &asset.source
        && provider == "google"
    {
        return Ok(json!({"fileData": {"mimeType": asset.media_type(), "fileUri": id}}));
    }
    let inline = shared::require_inline_media(route, asset)?;
    Ok(json!({"inlineData": {"mimeType": inline.mime, "data": inline.base64}}))
}

pub struct Gemini;

impl Protocol for Gemini {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        Ok(finalize(body_fields(request)?))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(GeminiParser::new(request))
    }
    fn sanitizer(&self) -> Option<&'static str> {
        Some("gemini")
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(Gemini)
}

/// `gemini` route (Google AI Studio).
pub fn route() -> Route {
    Route::new(
        ADAPTER,
        protocol(),
        Endpoint::dynamic(Some(DEFAULT_BASE_URL), |request, _| {
            format!("/models/{}:streamGenerateContent?alt=sse", request.model.id)
        }),
        Framing::Sse,
    )
    .initial_provider("google", Some("google"))
    .continuation()
}

/// Vertex Gemini body: `serviceTier` removed, `labels` (string values) appended.
pub struct VertexGemini;

impl Protocol for VertexGemini {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let mut f = body_fields(request)?;
        f.shift_remove("serviceTier");
        let labels = request.po("labels").and_then(Value::as_object).map(|l| {
            Value::Object(
                l.iter()
                    .filter(|(_, v)| v.is_string())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        });
        f.insert("labels".into(), labels);
        Ok(finalize(f))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(GeminiParser::new(request))
    }
    fn sanitizer(&self) -> Option<&'static str> {
        Some("gemini")
    }
}

pub fn vertex_protocol() -> Arc<dyn Protocol> {
    Arc::new(VertexGemini)
}
