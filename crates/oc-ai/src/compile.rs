//! Request compilation (`route/client.ts` prepareRequest, `tool-history.ts`, `effort-updates.ts`,
//! `cache-policy.ts`, `protocols/utils/tool-schema.ts`, `utils/gemini-json-schema.ts`).

use crate::error::AIError;
use crate::types::*;

mod cache;
mod schema;
mod tool_history;

pub use cache::{apply_cache_policy, openai_request_ttl, places_markers, request_ttl};
use schema::{dedupe_tools, project_tools, sanitizer_for};
pub use schema::{gemini_schema, moonshot_schema};
pub use tool_history::normalize_tool_history;

// ---------------------------------------------------------------------------------------------
// Effort updates
// ---------------------------------------------------------------------------------------------

/// `effortUpdate(message)`.
pub fn effort_update(message: &Message) -> Option<&EffortPart> {
    if message.role != Role::System || message.content.len() != 1 {
        return None;
    }
    match &message.content[0] {
        ContentPart::Effort(e) => Some(e),
        _ => None,
    }
}

pub fn strip_effort_updates(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|m| effort_update(m).is_none())
        .cloned()
        .collect()
}

/// `resolveEffortUpdates(request, current)` → (messages, effort).
pub fn resolve_effort_updates(
    request: &LLMRequest,
    current: Option<String>,
) -> (Vec<Message>, Option<String>) {
    let updates: Vec<&EffortPart> = request.messages.iter().filter_map(effort_update).collect();
    if updates.is_empty() {
        return (request.messages.clone(), current);
    }
    if updates.last().and_then(|u| u.effort.clone()) != current {
        return (strip_effort_updates(&request.messages), current);
    }
    (request.messages.clone(), updates[0].previous.clone())
}

/// `resolveRequestOptions`: tool history normalization + defaults merging.
pub fn resolve_request_options(request: &LLMRequest) -> LLMRequest {
    let mut req = request.clone();
    req.messages = normalize_tool_history(&request.messages);
    let route = &req.model.route.defaults;
    let model = req.model.defaults.clone().unwrap_or_default();
    req.generation = Some(
        GenerationOptions::merge(&[
            route.generation.as_ref(),
            model.generation.as_ref(),
            request.generation.as_ref(),
        ])
        .unwrap_or_default(),
    );
    // Models that reject a sampling knob fail the whole request, so drop
    // the ones the catalog marks unsupported (upstream route/client.ts).
    if let Some(generation) = req.generation.as_mut() {
        if req.model.temperature == Some(false) {
            generation.temperature = None;
        }
        if req.model.top_p == Some(false) {
            generation.top_p = None;
        }
        if req.model.top_k == Some(false) {
            generation.top_k = None;
        }
    }
    req.provider_options = crate::json::merge_records(&[
        route.provider_options.as_ref(),
        model.provider_options.as_ref(),
        request.provider_options.as_ref(),
    ]);
    req.http = HttpOptions::merge(&[
        route.http.as_ref(),
        model.http.as_ref(),
        request.http.as_ref(),
    ]);
    req
}

/// The first step of `compile`: media URLs, provider refs and tool-result file URIs that name a local file
/// (`file:`) must be read before sending.
pub fn reject_local_file_references(request: &LLMRequest) -> Result<(), AIError> {
    static FILE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)^\s*file:").expect("constant regex pattern is valid")
    });
    let local = request
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .any(|part| match part {
            ContentPart::Media(m) => match &m.media.source {
                crate::media::MediaSource::Url { url, .. } => FILE.is_match(url),
                crate::media::MediaSource::Ref { id, .. } => FILE.is_match(id),
                _ => false,
            },
            ContentPart::ToolResult(r) => match &r.result {
                ToolResultValue::Content(items) => items.iter().any(
                    |item| matches!(item, ToolContent::File { uri, .. } if FILE.is_match(uri)),
                ),
                _ => false,
            },
            _ => false,
        });
    if local {
        return Err(AIError::invalid_request(
            "Local file references must be read with Media.file(path) before sending",
        ));
    }
    Ok(())
}

/// `prepareRequest`: full compile pipeline before protocol lowering.
pub fn prepare_request(request: &LLMRequest) -> LLMRequest {
    let mut req = resolve_request_options(request);
    let sanitizer = sanitizer_for(&req);
    req.tools = project_tools(&dedupe_tools(&req.tools), sanitizer.as_deref());
    if !req.model.route.protocol.supports_effort_updates(&req) {
        req.messages = strip_effort_updates(&req.messages);
    }
    apply_cache_policy(&mut req);
    if let Some(headers_fn) = req.model.route.headers.clone() {
        let headers = headers_fn(&req);
        req.http = HttpOptions::merge(&[Some(&HttpOptions::headers(headers)), req.http.as_ref()]);
    }
    req
}

#[cfg(test)]
mod tests;
