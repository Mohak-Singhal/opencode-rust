//! Seedance queued-video API for Volcengine Ark and BytePlus ModelArk.
//!
//! Port of OpenCode v2.4.2 packages/ai/src/protocols/seedance-video.ts.
//! No network access is needed for these provider-contract unit tests.

use super::*;
use crate::media::{MediaKind, MediaSource};
use crate::route::media::{Failure, MediaReference};
use serde_json::{Map, Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub const VOLCENGINE_BASE_URL: &str = "https://ark.cn-beijing.volces.com/api/v3";
pub const BYTEPLUS_BASE_URL: &str = "https://ark.ap-southeast.bytepluses.com/api/v3";
pub const PATH: &str = "/contents/generations/tasks";
const OUTPUT_RETENTION_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

static VOLCENGINE: once_cell::sync::Lazy<Identity> = once_cell::sync::Lazy::new(|| Identity {
    id: "seedance-video".into(),
    name: "Seedance Video".into(),
    provider: "volcengine".into(),
});
static BYTEPLUS: once_cell::sync::Lazy<Identity> = once_cell::sync::Lazy::new(|| Identity {
    id: "seedance-video".into(),
    name: "Seedance Video".into(),
    provider: "byteplus".into(),
});

#[derive(Clone, Copy)]
enum Region {
    Volcengine,
    Byteplus,
}
struct SeedanceVideo {
    region: Region,
}

fn asset_item(
    asset: &MediaAsset,
    kind: &str,
    role: &str,
    provider: &str,
) -> Result<Value, AIError> {
    let reference = match media::media_reference(asset, Some(provider), "Seedance Video")? {
        MediaReference::Ref(id) => format!("asset://{id}"),
        other => other.value().to_owned(),
    };
    Ok(json!({"type":kind, kind:{"url":reference}, "role":role}))
}

fn task_path(id: &str) -> String {
    // encodeURIComponent: do not allow IDs to turn a single path segment into more segments.
    let suffix: String = id
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    format!("{PATH}/{suffix}")
}

fn task(response: &MediaResponse, route: &Identity) -> Result<Value, AIError> {
    let value = value(response, route)?;
    if !value.is_object() || !value.get("status").is_some_and(Value::is_string) {
        return Err(route.invalid(response, "Seedance task response requires string status"));
    }
    Ok(value)
}

fn state(value: &str) -> VideoStatus {
    // Ark's state mapping is precise; never silently treat an unknown state as a success.
    let mapped = match value {
        "queued" | "running" => VideoState::Running,
        "succeeded" => VideoState::Completed,
        "failed" => VideoState::Failed,
        "cancelled" => VideoState::Cancelled,
        "expired" => VideoState::Expired,
        _ => VideoState::Unknown(value.to_string()),
    };
    let reason = match &mapped {
        VideoState::Failed => Some(VideoFailureReason::Failed),
        VideoState::Cancelled => Some(VideoFailureReason::Cancelled),
        VideoState::Expired => Some(VideoFailureReason::Expired),
        VideoState::Unknown(_) => Some(VideoFailureReason::Unknown),
        _ => None,
    };
    VideoStatus {
        state: mapped,
        reason,
        progress: None,
        error: None,
    }
}

fn failed_task(task: &Value, response: &MediaResponse, route: &Identity) -> AIError {
    let code = task.pointer("/error/code").and_then(Value::as_str);
    let detail = task.pointer("/error/message").and_then(Value::as_str);
    let message = format!(
        "Seedance Video generation failed{}{}",
        code.map(|c| format!(" ({c})")).unwrap_or_default(),
        detail.map(|m| format!(": {m}")).unwrap_or_default()
    );
    if code.is_some_and(|c| c.contains("SensitiveContentDetected")) {
        return route.content_policy(response, message);
    }
    let category = match code.and_then(|c| c.split('.').next()) {
        Some(
            "InvalidParameter" | "MissingParameter" | "InvalidArgumentError" | "InvalidImageURL",
        ) => Failure::InvalidRequest,
        Some("AuthenticationError" | "AccessDenied") => Failure::Authentication,
        Some("QuotaExceeded" | "RateLimitExceeded") => Failure::RateLimit,
        _ => Failure::ProviderInternal,
    };
    route.failed(response, message, category)
}

impl SeedanceVideo {
    fn decode_result_with_job_id(
        &self,
        response: &MediaResponse,
        requested_job_id: Option<&str>,
    ) -> Result<VideoResult, AIError> {
        let body = task(response, self.identity())?;
        // Upstream's PollContext.token is the caller's ID, independent of the response body.
        let id = requested_job_id
            .or_else(|| body.get("id").and_then(Value::as_str))
            .unwrap_or("");
        let route = self.identity();
        match state(body["status"].as_str().expect("validated task status")).state {
            // A result read before the job could produce one is a
            // `JobIncomplete` typed outcome (2.5.1 `output.unfinished`).
            VideoState::Running => {
                return Err(route.unfinished(
                    response,
                    crate::error::JobState::Running,
                    id,
                    None,
                ));
            }
            VideoState::Failed => return Err(failed_task(&body, response, route)),
            VideoState::Cancelled => {
                return Err(route.unfinished(
                    response,
                    crate::error::JobState::Cancelled,
                    id,
                    None,
                ));
            }
            VideoState::Expired => {
                return Err(route.unfinished(
                    response,
                    crate::error::JobState::Expired,
                    id,
                    None,
                ));
            }
            VideoState::Completed => {}
            other => {
                return Err(route.invalid(response, format!("Unknown Seedance state: {other:?}")));
            }
        }

        let Some(url) = body.pointer("/content/video_url").and_then(Value::as_str) else {
            return Err(self
                .identity()
                .invalid(response, "Seedance Video completed without a video URL"));
        };
        let duration = match (
            body.get("frames").and_then(Value::as_f64),
            body.get("framespersecond").and_then(Value::as_f64),
        ) {
            (Some(frames), Some(fps)) if fps != 0.0 => Some(frames / fps),
            _ => body.get("duration").and_then(Value::as_f64),
        };
        let mut video = url_asset(url.into(), duration);
        if let MediaSource::Url {
            media_type,
            expires_at,
            ..
        } = &mut video.source
        {
            *media_type = Some(
                if body.get("output_format").and_then(Value::as_str) == Some("mov") {
                    "video/quicktime"
                } else {
                    "video/mp4"
                }
                .into(),
            );
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
            *expires_at = Some(
                body.get("updated_at")
                    .and_then(Value::as_f64)
                    .map_or(now_ms, |sec| sec * 1000.0)
                    + OUTPUT_RETENTION_MS,
            );
        }
        let mut metadata = Map::new();
        for (from, to) in [
            ("model", "model"),
            ("seed", "seed"),
            ("ratio", "ratio"),
            ("resolution", "resolution"),
            ("duration", "duration"),
            ("frames", "frames"),
            ("framespersecond", "framesPerSecond"),
            ("generate_audio", "generateAudio"),
            ("output_format", "outputFormat"),
            ("draft", "draft"),
            ("service_tier", "serviceTier"),
        ] {
            if let Some(data) = body.get(from).filter(|v| !v.is_null()) {
                metadata.insert(to.into(), data.clone());
            }
        }
        if !id.is_empty() {
            metadata.insert("taskId".into(), json!(id));
        }
        if let Some(url) = body
            .pointer("/content/last_frame_url")
            .filter(|v| !v.is_null())
        {
            metadata.insert("lastFrameUrl".into(), url.clone());
        }
        let usage = body
            .pointer("/usage/completion_tokens")
            .filter(|v| v.is_number())
            .map(|v| {
                let mut usage = json!({"type":"tokens","output":v});
                if let Some(total) = body
                    .pointer("/usage/total_tokens")
                    .filter(|v| v.is_number())
                {
                    usage["total"] = total.clone();
                }
                usage
            });
        let mut providers = Map::new();
        providers.insert(self.identity().provider.clone(), Value::Object(metadata));
        Ok(VideoResult {
            videos: vec![video],
            usage,
            provider_metadata: Some(providers),
        })
    }
}

impl VideoProtocol for SeedanceVideo {
    fn identity(&self) -> &Identity {
        match self.region {
            Region::Volcengine => &VOLCENGINE,
            Region::Byteplus => &BYTEPLUS,
        }
    }

    fn start_path(&self, _: &VideoRequest) -> String {
        PATH.into()
    }

    fn start_body(&self, request: &VideoRequest) -> Result<Value, AIError> {
        let provider = &self.identity().provider;
        let mut content = Vec::new();
        if !request.prompt.is_empty() {
            content.push(json!({"type":"text","text":request.prompt}));
        }
        if let Some(start) = &request.start {
            content.push(asset_item(start, "image_url", "first_frame", provider)?);
        }
        if let Some(end) = &request.end {
            content.push(asset_item(end, "image_url", "last_frame", provider)?);
        }
        for reference in &request.references {
            let (kind, role) = match reference.kind() {
                MediaKind::Video => ("video_url", "reference_video"),
                MediaKind::Audio => ("audio_url", "reference_audio"),
                _ => ("image_url", "reference_image"),
            };
            content.push(asset_item(reference, kind, role, provider)?);
        }
        if let Some(draft_task) = request
            .provider_options
            .as_ref()
            .and_then(|opts| opts.get("draft_task"))
        {
            content.push(json!({"type":"draft_task","draft_task":draft_task}));
        }
        let mut body = json!({"model":request.model.id,"content":content});
        let data = body.as_object_mut().expect("static JSON object");
        if let Some(duration) = request.duration {
            data.insert("duration".into(), json!(duration));
        }
        if let Some(aspect) = &request.aspect {
            data.insert(
                "ratio".into(),
                json!(if aspect == "auto" { "adaptive" } else { aspect }),
            );
        }
        if let Some(resolution) = &request.resolution {
            data.insert("resolution".into(), json!(resolution));
        }
        if let Some(sound) = request.sound {
            data.insert("generate_audio".into(), json!(sound));
        }
        if let Some(options) = &request.provider_options {
            for (key, value) in options {
                if key != "draft_task" {
                    data.insert(key.clone(), value.clone());
                }
            }
        }
        // The shared Video client applies the optional request.http.body overlay afterwards.
        Ok(body)
    }

    fn decode_start(&self, response: &MediaResponse) -> Result<String, AIError> {
        let body = value(response, self.identity())?;
        body.get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                self.identity()
                    .invalid(response, "Seedance response has no id")
            })
    }

    fn status_path(&self, id: &str) -> String {
        task_path(id)
    }

    fn decode_status(&self, response: &MediaResponse) -> Result<VideoStatus, AIError> {
        let body = task(response, self.identity())?;
        let status = state(body["status"].as_str().expect("validated task status"));
        super::reject_unknown_status(response, self.identity(), status)
    }

    fn decode_result(&self, response: &MediaResponse) -> Result<VideoResult, AIError> {
        self.decode_result_with_job_id(response, None)
    }

    fn decode_result_for_job(
        &self,
        response: &MediaResponse,
        job_id: &str,
    ) -> Result<VideoResult, AIError> {
        self.decode_result_with_job_id(response, Some(job_id))
    }

    fn cancel_path(&self, id: &str) -> Option<String> {
        Some(task_path(id))
    }
}

fn model(
    id: &str,
    deployment: &Deployment,
    options: Option<crate::json::Object>,
    region: Region,
) -> VideoModel {
    let mut deployment = deployment.clone();
    if deployment.base_url.is_none() {
        deployment.base_url = Some(
            match region {
                Region::Volcengine => VOLCENGINE_BASE_URL,
                Region::Byteplus => BYTEPLUS_BASE_URL,
            }
            .into(),
        );
    }
    VideoModel::from_route(Arc::new(SeedanceVideo { region }), id, &deployment, options)
}

pub fn volcengine_model(
    id: &str,
    deployment: &Deployment,
    options: Option<crate::json::Object>,
) -> VideoModel {
    model(id, deployment, options, Region::Volcengine)
}

pub fn byteplus_model(
    id: &str,
    deployment: &Deployment,
    options: Option<crate::json::Object>,
) -> VideoModel {
    model(id, deployment, options, Region::Byteplus)
}

#[cfg(test)]
mod tests;
