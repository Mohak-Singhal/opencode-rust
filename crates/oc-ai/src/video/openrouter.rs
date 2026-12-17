//! OpenRouter queued video generation (`protocols/openrouter-video.ts`).

use super::*;
use crate::media::{MediaKind, MediaSource};
use crate::route::media::{Failure, MediaReference};
use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const PATH: &str = "/videos";

static ROUTE: Lazy<Identity> = Lazy::new(|| Identity {
    id: "openrouter-video".into(),
    name: "OpenRouter Video".into(),
    provider: "openrouter".into(),
});

pub struct OpenRouterVideo;

#[derive(Debug, Deserialize)]
struct StartResponse {
    id: String,
    // reason: decoded to validate the response shape; only `id` is read.
    #[allow(dead_code)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Usage {
    cost: Option<f64>,
    is_byok: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct Job {
    id: Option<String>,
    generation_id: Option<String>,
    status: String,
    unsigned_urls: Option<Vec<String>>,
    expires_at: Option<f64>,
    error: Option<String>,
    usage: Option<Usage>,
}

fn map_status(raw: &str) -> VideoStatus {
    let (state, reason) = match raw {
        "completed" => (VideoState::Completed, None),
        "failed" => (VideoState::Failed, Some(VideoFailureReason::Failed)),
        "cancelled" => (VideoState::Cancelled, Some(VideoFailureReason::Cancelled)),
        "expired" => (VideoState::Expired, Some(VideoFailureReason::Expired)),
        // `pending`, `in_progress`, and unknown statuses stay running (`MediaProtocol.status`).
        _ => (VideoState::Running, None),
    };
    VideoStatus {
        state,
        reason,
        progress: None,
        error: None,
    }
}

fn resolution(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_digit() && bytes[1] == b'k' {
        value.to_ascii_uppercase()
    } else {
        value.to_string()
    }
}

fn urlencoding(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn image_part(asset: &MediaAsset, frame_type: &str) -> Result<Value, AIError> {
    let reference = media::media_reference(asset, None, &ROUTE.name)?;
    Ok(json!({
        "type": "image_url",
        "image_url": { "url": reference.value() },
        "frame_type": frame_type,
    }))
}

fn reference_part(asset: &MediaAsset) -> Result<Value, AIError> {
    // OpenRouter rejects inline video and audio ("Only HTTPS URLs are allowed"); inline images work.
    let kind = asset.kind();
    if matches!(kind, MediaKind::Video | MediaKind::Audio)
        && !matches!(asset.source, MediaSource::Url { .. })
    {
        let label = if kind == MediaKind::Video {
            "video"
        } else {
            "audio"
        };
        return Err(ROUTE.unsupported(
            "video.references",
            format!(
                "{} only takes reference {label} as http(s) URLs",
                ROUTE.name
            ),
        ));
    }
    let reference = media::media_reference(asset, None, &ROUTE.name)?;
    let url = match reference {
        MediaReference::DataUrl(v) | MediaReference::Url(v) | MediaReference::Ref(v) => v,
    };
    Ok(match kind {
        MediaKind::Video => json!({ "type": "video_url", "video_url": { "url": url } }),
        MediaKind::Audio => json!({ "type": "audio_url", "audio_url": { "url": url } }),
        _ => json!({ "type": "image_url", "image_url": { "url": url } }),
    })
}

fn content_policy_message(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("content policy") || lower.contains("moderat")
}

impl VideoProtocol for OpenRouterVideo {
    fn identity(&self) -> &Identity {
        &ROUTE
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.into()
    }

    fn start_body(&self, req: &VideoRequest) -> Result<Value, AIError> {
        let mut frames = Vec::new();
        if let Some(start) = &req.start {
            frames.push(image_part(start, "first_frame")?);
        }
        if let Some(end) = &req.end {
            frames.push(image_part(end, "last_frame")?);
        }
        let mut input_references = Vec::with_capacity(req.references.len());
        for asset in &req.references {
            input_references.push(reference_part(asset)?);
        }
        let mut base = Map::new();
        base.insert("model".into(), json!(req.model.id));
        base.insert("prompt".into(), json!(req.prompt));
        if !frames.is_empty() {
            base.insert("frame_images".into(), Value::Array(frames));
        }
        if !input_references.is_empty() {
            base.insert("input_references".into(), Value::Array(input_references));
        }
        if let Some(duration) = req.duration {
            base.insert("duration".into(), crate::json::num(duration));
        }
        // Leaving the aspect ratio out is how OpenRouter follows the input image on models that can.
        if let Some(aspect) = &req.aspect
            && aspect != "auto"
        {
            base.insert("aspect_ratio".into(), json!(aspect));
        }
        if let Some(res) = &req.resolution {
            base.insert("resolution".into(), json!(resolution(res)));
        }
        if let Some(sound) = req.sound {
            base.insert("generate_audio".into(), json!(sound));
        }
        let merged = merge_records(&[Some(&base), req.provider_options.as_ref()]).unwrap_or(base);
        Ok(Value::Object(merged))
    }

    fn decode_start(&self, response: &MediaResponse) -> Result<String, AIError> {
        let started: StartResponse = ROUTE.decode_json(response)?;
        Ok(started.id)
    }

    fn status_path(&self, id: &str) -> String {
        format!("{PATH}/{}", urlencoding(id))
    }

    fn decode_status(&self, response: &MediaResponse) -> Result<VideoStatus, AIError> {
        let job: Job = ROUTE.decode_json(response)?;
        Ok(map_status(&job.status))
    }

    fn decode_result(&self, response: &MediaResponse) -> Result<VideoResult, AIError> {
        self.decode_result_for_job(response, "")
    }

    fn decode_result_for_job(
        &self,
        response: &MediaResponse,
        job_id: &str,
    ) -> Result<VideoResult, AIError> {
        let job: Job = ROUTE.decode_json(response)?;
        let token = if !job_id.is_empty() {
            job_id
        } else {
            job.id.as_deref().unwrap_or_default()
        };
        let status = map_status(&job.status);
        match status.state {
            VideoState::Running | VideoState::Queued => {
                return Err(ROUTE.pending(response, token));
            }
            VideoState::Failed => {
                let suffix = job
                    .error
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default();
                let message = format!("{} generation failed{suffix}", ROUTE.name);
                if job.error.as_deref().is_some_and(content_policy_message) {
                    return Err(ROUTE.content_policy(response, message));
                }
                return Err(ROUTE.failed(response, message, Failure::ProviderInternal));
            }
            VideoState::Cancelled | VideoState::Expired => {
                let state = if status.state == VideoState::Cancelled {
                    crate::error::JobState::Cancelled
                } else {
                    crate::error::JobState::Expired
                };
                let detail = job.error.as_deref().filter(|s| !s.is_empty());
                return Err(ROUTE.unfinished(response, state, token, detail));
            }
            VideoState::Completed => {}
            VideoState::Unknown(_) => {
                let quoted = serde_json::to_string(&job.status)
                    .unwrap_or_else(|_| format!("\"{}\"", job.status));
                return Err(ROUTE.invalid(
                    response,
                    format!("{} reported an unknown job status: {quoted}", ROUTE.name),
                ));
            }
        }
        let urls = job.unsigned_urls.unwrap_or_default();
        if urls.is_empty() {
            return Err(ROUTE.invalid(
                response,
                format!("{} completed without a video URL", ROUTE.name),
            ));
        }
        let expires_at = job.expires_at.map(|s| s * 1000.0);
        let videos = urls
            .into_iter()
            .map(|url| MediaAsset {
                source: MediaSource::Url {
                    url,
                    media_type: Some("video/mp4".into()),
                    expires_at,
                },
                info: None,
                provider_metadata: None,
                headers: None,
            })
            .collect();
        let mut meta = Map::new();
        meta.insert("id".into(), json!(token));
        if let Some(generation_id) = job.generation_id {
            meta.insert("generationId".into(), json!(generation_id));
        }
        if let Some(usage) = &job.usage {
            if let Some(cost) = usage.cost {
                meta.insert("cost".into(), json!(cost));
            }
            if let Some(is_byok) = usage.is_byok {
                meta.insert("isByok".into(), json!(is_byok));
            }
        }
        let mut provider_metadata = Map::new();
        provider_metadata.insert("openrouter".into(), Value::Object(meta));
        Ok(VideoResult {
            videos,
            usage: None,
            provider_metadata: Some(provider_metadata),
        })
    }

    fn result_needs_credentials(&self) -> bool {
        true
    }
}

pub fn model(
    id: &str,
    deployment: &Deployment,
    provider_options: Option<crate::json::Object>,
) -> VideoModel {
    let protocol = Arc::new(OpenRouterVideo);
    let mut d = deployment.clone();
    if d.base_url.is_none() {
        d.base_url = Some(DEFAULT_BASE_URL.into());
    }
    VideoModel::from_route(protocol, id, &d, provider_options)
}

#[cfg(test)]
mod tests;
