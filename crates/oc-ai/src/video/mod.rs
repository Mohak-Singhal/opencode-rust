//! Asynchronous video generation (`packages/ai/src/video.ts`, `video-client.ts`).
//!
//! The provider job ID is durable: callers can persist it alongside a model reference and later poll, fetch, or
//! cancel without keeping a request object alive.

pub mod google_interactions;
pub mod meta;
pub mod minimax;
pub mod openrouter;
pub mod seedance;
pub mod xai;

use crate::error::AIError;
use crate::json::{encode, merge_records};
use crate::media::MediaAsset;
use crate::route::auth::{self, Auth};
use crate::route::media::{
    self, Deployment, Identity, MediaCall, MediaEndpoint, MediaPath, MediaResponse,
};
use crate::types::HttpOptions;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Expired,
    #[serde(untagged)]
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoFailureReason {
    Failed,
    Cancelled,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoStatus {
    pub state: VideoState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<VideoFailureReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoJob {
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoResult {
    pub videos: Vec<MediaAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<crate::json::Object>,
}

#[derive(Clone)]
pub struct VideoRequest {
    pub model: VideoModel,
    pub prompt: String,
    pub start: Option<MediaAsset>,
    pub end: Option<MediaAsset>,
    pub references: Vec<MediaAsset>,
    pub duration: Option<f64>,
    pub aspect: Option<String>,
    pub resolution: Option<String>,
    pub sound: Option<bool>,
    pub provider_options: Option<crate::json::Object>,
    pub http: Option<HttpOptions>,
}
impl VideoRequest {
    pub fn new(model: VideoModel, prompt: impl Into<String>) -> Self {
        Self {
            model,
            prompt: prompt.into(),
            start: None,
            end: None,
            references: vec![],
            duration: None,
            aspect: None,
            resolution: None,
            sound: None,
            provider_options: None,
            http: None,
        }
    }
}

/// Provider protocol operations. A provider can omit cancellation; the client reports it as unsupported.
pub trait VideoProtocol: Send + Sync {
    fn identity(&self) -> &Identity;
    fn start_path(&self, request: &VideoRequest) -> String;
    fn start_body(&self, request: &VideoRequest) -> Result<Value, AIError>;
    fn decode_start(&self, response: &MediaResponse) -> Result<String, AIError>;
    fn status_path(&self, id: &str) -> String;
    fn decode_status(&self, response: &MediaResponse) -> Result<VideoStatus, AIError>;
    fn result_path(&self, id: &str) -> String {
        self.status_path(id)
    }
    fn decode_result(&self, response: &MediaResponse) -> Result<VideoResult, AIError>;
    /// The polled job ID is authoritative even when a provider response lacks an ID.
    /// Existing provider decoders retain their previous semantics unless they opt in.
    fn decode_result_for_job(
        &self,
        response: &MediaResponse,
        _job_id: &str,
    ) -> Result<VideoResult, AIError> {
        self.decode_result(response)
    }
    fn cancel_path(&self, _id: &str) -> Option<String> {
        None
    }
    fn cancel_method(&self) -> &'static str {
        "DELETE"
    }
    fn result_needs_credentials(&self) -> bool {
        false
    }
}

#[derive(Clone)]
pub struct VideoModel {
    pub id: String,
    pub provider: String,
    pub route: Arc<VideoRoute>,
    pub http: Option<HttpOptions>,
    pub provider_options: Option<crate::json::Object>,
}
impl std::fmt::Debug for VideoModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoModel")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("route", &self.route.protocol.identity().id)
            .finish()
    }
}

pub struct VideoRoute {
    pub protocol: Arc<dyn VideoProtocol>,
    pub base_url: Option<String>,
    pub auth: Arc<dyn Auth>,
    pub headers: Option<IndexMap<String, String>>,
    pub http: Option<HttpOptions>,
}

impl VideoModel {
    pub fn from_route(
        protocol: Arc<dyn VideoProtocol>,
        id: &str,
        deployment: &Deployment,
        provider_options: Option<crate::json::Object>,
    ) -> Self {
        Self {
            id: id.into(),
            provider: protocol.identity().provider.clone(),
            route: Arc::new(VideoRoute {
                protocol,
                base_url: deployment.base_url.clone(),
                auth: deployment.auth.clone(),
                headers: deployment.headers.clone(),
                http: deployment.http.clone(),
            }),
            http: deployment.http.clone(),
            provider_options,
        }
    }
}

fn resolved(request: &VideoRequest) -> VideoRequest {
    let mut headers = request.model.route.headers.clone().unwrap_or_default();
    if let Some(h) = &request.model.http {
        for (k, v) in h.headers.iter().flatten() {
            headers.insert(k.clone(), v.clone());
        }
    }
    if let Some(h) = &request.http {
        for (k, v) in h.headers.iter().flatten() {
            headers.insert(k.clone(), v.clone());
        }
    }
    let http = Some(HttpOptions {
        headers: (!headers.is_empty()).then_some(headers),
        ..Default::default()
    });
    let provider_options = merge_records(&[
        request.model.provider_options.as_ref(),
        request.provider_options.as_ref(),
    ]);
    VideoRequest {
        http,
        provider_options,
        ..request.clone()
    }
}

fn endpoint(model: &VideoModel, path: &str) -> MediaEndpoint<()> {
    MediaEndpoint {
        base_url: model.route.base_url.clone(),
        path: MediaPath::Static(path.into()),
        query: IndexMap::new(),
    }
}

fn merged_headers(model: &VideoModel, http: Option<&HttpOptions>) -> crate::route::Headers {
    let mut raw = model.route.headers.clone().unwrap_or_default();
    if let Some(h) = http.and_then(|h| h.headers.as_ref()) {
        for (k, v) in h {
            raw.insert(k.clone(), v.clone());
        }
    }
    crate::route::normalize_headers(&raw)
}

pub async fn same_origin_headers(
    model: &VideoModel,
    target_url: &str,
) -> Result<Option<IndexMap<String, String>>, AIError> {
    let Ok(target) = url::Url::parse(target_url) else {
        return Ok(None);
    };
    let Some(base_str) = model.route.base_url.as_deref() else {
        return Ok(None);
    };
    let Ok(base) = url::Url::parse(base_str) else {
        return Ok(None);
    };
    if target.origin() != base.origin() {
        return Ok(None);
    }
    let headers = merged_headers(model, model.http.as_ref());
    let authorized = auth::apply(
        model.route.auth.as_ref(),
        auth::AuthInput {
            method: "GET",
            url: target_url,
            body: "",
            headers,
        },
    )
    .await?;
    Ok((!authorized.is_empty()).then_some(authorized))
}

async fn call(
    client: &reqwest::Client,
    model: &VideoModel,
    method: &str,
    path: &str,
    body: Option<Value>,
    http: Option<&HttpOptions>,
) -> Result<MediaResponse, AIError> {
    let mut url = if path.starts_with("http://") || path.starts_with("https://") {
        url::Url::parse(path)
            .map_err(|e| AIError::invalid_request(format!("Invalid URL {path}: {e}")))?
    } else {
        endpoint(model, path).render(&())?
    };
    if let Some(query) = http.and_then(|h| h.query.as_ref()) {
        for (k, v) in query {
            url.query_pairs_mut().append_pair(k, v);
        }
    }
    let text = body.as_ref().map(encode).unwrap_or_default();
    let headers = merged_headers(model, http);
    let headers = auth::apply(
        model.route.auth.as_ref(),
        auth::AuthInput {
            method,
            url: url.as_str(),
            body: &text,
            headers,
        },
    )
    .await?;
    let request_body = body.map(|_| {
        (
            text.as_bytes().to_vec(),
            Some("application/json".to_string()),
        )
    });
    let call = MediaCall {
        method: method.into(),
        url: url.to_string(),
        headers,
        body: request_body,
        tls: http.and_then(|h| h.tls.clone()),
        timeouts: crate::route::transport::Timeouts::from_http(http),
    };
    media::execute(client, &call).await
}

fn decode_json(response: &MediaResponse, route: &Identity) -> Result<Value, AIError> {
    serde_json::from_slice(&response.body)
        .map_err(|e| route.invalid(response, format!("Invalid JSON response: {e}")))
}

fn status_unknown(value: &str) -> VideoStatus {
    let state = match value.to_ascii_lowercase().as_str() {
        "queued" => VideoState::Queued,
        "pending" | "running" | "preparing" | "queueing" | "processing" => VideoState::Running,
        "succeeded" | "success" | "done" | "completed" => VideoState::Completed,
        "failed" | "fail" => VideoState::Failed,
        "cancelled" | "canceled" => VideoState::Cancelled,
        "expired" => VideoState::Expired,
        _ => VideoState::Unknown(value.to_string()),
    };
    let reason = match state {
        VideoState::Failed => Some(VideoFailureReason::Failed),
        VideoState::Cancelled => Some(VideoFailureReason::Cancelled),
        VideoState::Expired => Some(VideoFailureReason::Expired),
        VideoState::Unknown(_) => Some(VideoFailureReason::Unknown),
        _ => None,
    };
    VideoStatus {
        state,
        reason,
        progress: None,
        error: None,
    }
}

pub async fn start(client: &reqwest::Client, request: VideoRequest) -> Result<VideoJob, AIError> {
    let request = resolved(&request);
    let protocol = &request.model.route.protocol;
    let mut body = protocol.start_body(&request)?;
    if let (Value::Object(base), Some(extra)) = (
        &mut body,
        request.http.as_ref().and_then(|h| h.body.as_ref()),
    ) && let Some(merged) = merge_records(&[Some(base), Some(extra)])
    {
        *base = merged;
    }
    let http = request.http.as_ref().or(request.model.route.http.as_ref());
    let response = call(
        client,
        &request.model,
        "POST",
        &protocol.start_path(&request),
        Some(body),
        http,
    )
    .await?;
    Ok(VideoJob {
        id: protocol.decode_start(&response)?,
    })
}

pub async fn status(
    client: &reqwest::Client,
    model: &VideoModel,
    id: &str,
) -> Result<VideoStatus, AIError> {
    let protocol = &model.route.protocol;
    let response = call(
        client,
        model,
        "GET",
        &protocol.status_path(id),
        None,
        model.http.as_ref(),
    )
    .await?;
    protocol.decode_status(&response)
}

pub async fn result(
    client: &reqwest::Client,
    model: &VideoModel,
    id: &str,
) -> Result<VideoResult, AIError> {
    let protocol = &model.route.protocol;
    let response = call(
        client,
        model,
        "GET",
        &protocol.result_path(id),
        None,
        model.http.as_ref(),
    )
    .await?;
    let mut result = protocol.decode_result_for_job(&response, id)?;
    if protocol.result_needs_credentials() {
        for asset in &mut result.videos {
            if let crate::media::MediaSource::Url { url, .. } = &asset.source
                && let Some(headers) = same_origin_headers(model, url).await?
            {
                asset.headers = Some(headers);
            }
        }
    }
    Ok(result)
}

pub async fn cancel(client: &reqwest::Client, model: &VideoModel, id: &str) -> Result<(), AIError> {
    let protocol = &model.route.protocol;
    let Some(path) = protocol.cancel_path(id) else {
        return Err(AIError::unsupported(
            "video.cancel",
            format!(
                "{}/{} cannot cancel video generation",
                model.provider,
                protocol.identity().id
            ),
            Some(&model.provider),
            Some(&protocol.identity().id),
        ));
    };
    call(
        client,
        model,
        protocol.cancel_method(),
        &path,
        None,
        model.http.as_ref(),
    )
    .await?;
    Ok(())
}

/// A status whose provider value the mapping table did not recognize fails
/// rather than reading as running, which would poll until the deadline
/// (2.5.1 `MediaProtocol.status`).
pub(crate) fn reject_unknown_status(
    response: &MediaResponse,
    route: &Identity,
    status: VideoStatus,
) -> Result<VideoStatus, AIError> {
    if let VideoState::Unknown(raw) = &status.state {
        let quoted = serde_json::to_string(raw).unwrap_or_else(|_| format!("\"{raw}\""));
        return Err(route.invalid(
            response,
            format!("{} reported an unknown job status: {quoted}", route.name),
        ));
    }
    Ok(status)
}

pub(crate) fn value(response: &MediaResponse, route: &Identity) -> Result<Value, AIError> {
    decode_json(response, route)
}
pub(crate) fn url_asset(url: String, duration: Option<f64>) -> MediaAsset {
    let mut asset = MediaAsset::url(url, Some("video/mp4".into()));
    if let Some(seconds) = duration {
        asset.info = Some(crate::media::MediaInfo {
            duration_seconds: Some(seconds),
            ..Default::default()
        });
    }
    asset
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_status_mapping_keeps_unknown_states_and_failure_reason() {
        assert_eq!(status_unknown("Processing").state, VideoState::Running);
        assert_eq!(
            status_unknown("future-state").state,
            VideoState::Unknown("future-state".into())
        );
        assert_eq!(
            status_unknown("cancelled").reason,
            Some(VideoFailureReason::Cancelled)
        );
    }
}
