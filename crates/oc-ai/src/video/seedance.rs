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
        // Upstream MediaProtocol.STATUS defaults unknown future provider states to running.
        _ => VideoState::Running,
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
            VideoState::Running => {
                return Err(route.failed(
                    response,
                    format!("Seedance Video generation {id} has not finished; await it before reading the result"),
                    Failure::InvalidRequest,
                ));
            }
            VideoState::Failed => return Err(failed_task(&body, response, route)),
            VideoState::Cancelled => {
                return Err(route.failed(
                    response,
                    format!("Seedance Video task {id} was cancelled"),
                    Failure::InvalidRequest,
                ));
            }
            VideoState::Expired => {
                return Err(route.failed(
                    response,
                    format!("Seedance Video task {id} expired"),
                    Failure::InvalidRequest,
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
        Ok(state(
            body["status"].as_str().expect("validated task status"),
        ))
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
mod tests {
    use super::*;
    use crate::error::HttpContext;
    use crate::route::auth;
    use bytes::Bytes;

    fn sample(region: Region) -> VideoModel {
        let deployment = Deployment::new(auth::none(), None, None, None);
        model("seedance-1", &deployment, None, region)
    }
    fn response(payload: Value) -> MediaResponse {
        MediaResponse {
            http: HttpContext {
                url: "https://example.test/video".into(),
                status: 200,
                headers: Default::default(),
            },
            body: Bytes::from(serde_json::to_vec(&payload).unwrap()),
        }
    }

    #[test]
    fn video_models_use_provider_specific_routes_and_default_hosts() {
        for (region, provider, base) in [
            (Region::Volcengine, "volcengine", VOLCENGINE_BASE_URL),
            (Region::Byteplus, "byteplus", BYTEPLUS_BASE_URL),
        ] {
            let model = sample(region);
            assert_eq!(model.provider, provider);
            assert_eq!(model.route.base_url.as_deref(), Some(base));
            assert_eq!(model.route.protocol.identity().name, "Seedance Video");
            let request = VideoRequest::new(model.clone(), "hi");
            assert_eq!(model.route.protocol.start_path(&request), PATH);
            assert_eq!(
                model
                    .route
                    .protocol
                    .decode_start(&response(json!({"id":"task-123"})))
                    .unwrap(),
                "task-123"
            );
            assert!(
                model
                    .route
                    .protocol
                    .decode_start(&response(json!({})))
                    .is_err()
            );
        }
        let d = Deployment::new(
            auth::none(),
            Some("https://local.example/api/v3".into()),
            None,
            None,
        );
        assert_eq!(
            volcengine_model("x", &d, None).route.base_url.as_deref(),
            Some("https://local.example/api/v3")
        );
    }

    #[test]
    fn request_content_references_options_and_draft_follow_up() {
        let model = sample(Region::Byteplus);
        let mut request = VideoRequest::new(model, "Sea at dusk");
        request.start = Some(MediaAsset::url(
            "https://example.test/first.png",
            Some("image/png".into()),
        ));
        request.end = Some(MediaAsset::reference(
            "byteplus",
            "image_a",
            Some("image/png".into()),
        ));
        request.references = vec![
            MediaAsset::url("https://example.test/ref.mp4", Some("video/mp4".into())),
            MediaAsset::url("https://example.test/sound.mp3", Some("audio/mpeg".into())),
            MediaAsset::reference("byteplus", "image_b", Some("image/png".into())),
        ];
        request.duration = Some(5.0);
        request.aspect = Some("auto".into());
        request.resolution = Some("720p".into());
        request.sound = Some(false);
        request.provider_options = Some(
            json!({
                "draft_task":{"id":"draft-1"}, "frames": 120, "seed": 22, "ratio":"16:9"
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let actual = request.model.route.protocol.start_body(&request).unwrap();
        assert_eq!(
            actual,
            json!({
                "model":"seedance-1",
                "content":[
                    {"type":"text","text":"Sea at dusk"},
                    {"type":"image_url","image_url":{"url":"https://example.test/first.png"},"role":"first_frame"},
                    {"type":"image_url","image_url":{"url":"asset://image_a"},"role":"last_frame"},
                    {"type":"video_url","video_url":{"url":"https://example.test/ref.mp4"},"role":"reference_video"},
                    {"type":"audio_url","audio_url":{"url":"https://example.test/sound.mp3"},"role":"reference_audio"},
                    {"type":"image_url","image_url":{"url":"asset://image_b"},"role":"reference_image"},
                    {"type":"draft_task","draft_task":{"id":"draft-1"}}
                ],
                "duration":5.0,"ratio":"16:9","resolution":"720p",
                "generate_audio":false,"frames":120,"seed":22
            })
        );
        let mut invalid = VideoRequest::new(sample(Region::Volcengine), "");
        invalid.start = Some(MediaAsset::reference(
            "byteplus",
            "wrong",
            Some("image/png".into()),
        ));
        assert_eq!(
            invalid
                .model
                .route
                .protocol
                .start_body(&invalid)
                .unwrap_err()
                .tag(),
            "InvalidRequest"
        );
        assert_eq!(
            VideoRequest::new(sample(Region::Volcengine), "")
                .model
                .route
                .protocol
                .start_body(&VideoRequest::new(sample(Region::Volcengine), ""))
                .unwrap(),
            json!({"model":"seedance-1","content":[]})
        );
    }

    #[test]
    fn polling_status_and_safe_percent_escaped_job_paths() {
        let protocol = &sample(Region::Volcengine).route.protocol;
        assert_eq!(
            protocol.status_path("task/12 ?"),
            "/contents/generations/tasks/task%2F12%20%3F"
        );
        assert_eq!(
            protocol.result_path("job-id"),
            "/contents/generations/tasks/job-id"
        );
        assert_eq!(
            protocol.cancel_path("job-id").unwrap(),
            "/contents/generations/tasks/job-id"
        );
        for (wire, expected) in [
            ("queued", VideoState::Running),
            ("running", VideoState::Running),
            ("succeeded", VideoState::Completed),
            ("failed", VideoState::Failed),
            ("cancelled", VideoState::Cancelled),
            ("expired", VideoState::Expired),
            ("paused", VideoState::Running),
            ("constructor", VideoState::Running),
        ] {
            assert_eq!(
                protocol
                    .decode_status(&response(json!({"status":wire})))
                    .unwrap()
                    .state,
                expected
            );
        }
        assert!(
            protocol
                .decode_status(&response(json!({"unexpected":42})))
                .is_err()
        );
        assert_eq!(
            protocol
                .decode_result(&response(json!({"status":"running"})))
                .unwrap_err()
                .tag(),
            "InvalidRequest"
        );
        let pending = response(json!({"status":"queued","id":"cgt-1"}));
        let err = protocol.decode_result(&pending).unwrap_err();
        assert_eq!(err.tag(), "InvalidRequest");
        assert_eq!(
            err.message,
            "Seedance Video generation cgt-1 has not finished; await it before reading the result"
        );
        assert_eq!(err.body.as_deref(), Some(pending.text().as_str()));
    }

    #[test]
    fn completed_result_has_media_expiry_usage_and_correct_provider_metadata() {
        for region in [Region::Volcengine, Region::Byteplus] {
            let protocol = &sample(region).route.protocol;
            let result = protocol.decode_result(&response(json!({
                "id":"job-2","status":"succeeded","model":"seedance-1",
                "content":{"video_url":"https://example.test/v.mov","last_frame_url":"https://example.test/end.png"},
                "updated_at":1_800_000_000,"frames":120,"framespersecond":24,
                "duration":6,"seed":17,"ratio":"16:9","output_format":"mov",
                "generate_audio":false,"service_tier":"flex",
                "usage":{"completion_tokens":17,"total_tokens":21}
            }))).unwrap();
            assert_eq!(result.videos.len(), 1);
            assert_eq!(
                result.videos[0].info.as_ref().unwrap().duration_seconds,
                Some(5.0)
            );
            match &result.videos[0].source {
                MediaSource::Url {
                    url,
                    media_type,
                    expires_at,
                } => {
                    assert_eq!(url, "https://example.test/v.mov");
                    assert_eq!(media_type.as_deref(), Some("video/quicktime"));
                    assert_eq!(*expires_at, Some(1_800_086_400_000.0));
                }
                other => panic!("expected URL media, got {other:?}"),
            }
            assert_eq!(
                result.usage,
                Some(json!({"type":"tokens","output":17,"total":21}))
            );
            let metadata = result.provider_metadata.unwrap();
            let value = &metadata[protocol.identity().provider.as_str()];
            assert_eq!(value["taskId"], "job-2");
            assert_eq!(value["framesPerSecond"], 24);
            assert_eq!(value["generateAudio"], false);
            assert_eq!(value["lastFrameUrl"], "https://example.test/end.png");
        }
    }

    #[tokio::test]
    async fn provider_package_resolver_honors_explicit_auth_and_disabled_auth() {
        let settings = json!({"apiKey":"test-secret"});
        for (pkg, host) in [
            (
                "@opencode/ai/providers/volcengine/videos",
                VOLCENGINE_BASE_URL,
            ),
            ("@opencode/ai/providers/byteplus/videos", BYTEPLUS_BASE_URL),
        ] {
            let model = crate::providers::media::video_model(
                pkg,
                "seedance-test",
                settings.as_object().unwrap(),
            )
            .expect("video provider entrypoint")
            .unwrap();
            assert_eq!(model.route.base_url.as_deref(), Some(host));
            let headers = model
                .route
                .auth
                .apply(auth::AuthInput {
                    method: "POST",
                    url: host,
                    body: "{}",
                    headers: Default::default(),
                })
                .await
                .unwrap();
            assert_eq!(
                headers.get("authorization").map(String::as_str),
                Some("Bearer test-secret")
            );

            let disabled = json!({"apiKey":false});
            let no_key = crate::providers::media::video_model(
                pkg,
                "seedance-test",
                disabled.as_object().unwrap(),
            )
            .expect("video provider entrypoint")
            .unwrap();
            let headers = no_key
                .route
                .auth
                .apply(auth::AuthInput {
                    method: "POST",
                    url: host,
                    body: "{}",
                    headers: Default::default(),
                })
                .await
                .unwrap();
            assert!(!headers.contains_key("authorization"));
        }
    }

    #[test]
    fn polled_job_id_is_authoritative_without_response_id() {
        for region in [Region::Volcengine, Region::Byteplus] {
            let model = sample(region);
            let protocol = &model.route.protocol;
            let completed = response(json!({
                "status": "succeeded",
                "content": { "video_url": "https://example.test/output.mp4" },
            }));
            let actual = protocol
                .decode_result_for_job(&completed, "cgt-request-token")
                .expect("completed video with body without id");
            let metadata = actual.provider_metadata.expect("provider metadata");
            assert_eq!(
                metadata[protocol.identity().provider.as_str()]["taskId"],
                "cgt-request-token"
            );

            let pending = response(json!({"status": "queued"}));
            let err = protocol
                .decode_result_for_job(&pending, "cgt-request-token")
                .unwrap_err();
            assert_eq!(err.tag(), "InvalidRequest");
            assert_eq!(
                err.message,
                "Seedance Video generation cgt-request-token has not finished; await it before reading the result"
            );
            let cancelled = response(json!({"status":"cancelled"}));
            let err = protocol
                .decode_result_for_job(&cancelled, "cgt-request-token")
                .unwrap_err();
            assert_eq!(
                err.message,
                "Seedance Video task cgt-request-token was cancelled"
            );
            let other = response(json!({
                "id": "server-incorrect-id",
                "status": "succeeded",
                "content": { "video_url": "https://example.test/output.mp4" },
            }));
            let metadata = protocol
                .decode_result_for_job(&other, "cgt-request-token")
                .unwrap()
                .provider_metadata
                .unwrap();
            assert_eq!(
                metadata[protocol.identity().provider.as_str()]["taskId"],
                "cgt-request-token"
            );
        }
    }

    #[test]
    fn failure_codes_are_classified_like_upstream() {
        let protocol = &sample(Region::Volcengine).route.protocol;
        for (code, expected) in [
            ("InvalidParameter.TaskTypeConstraint", "InvalidRequest"),
            ("MissingParameter", "InvalidRequest"),
            ("AuthenticationError", "Authentication"),
            ("AccessDenied", "Authentication"),
            ("RateLimitExceeded", "RateLimit"),
            ("QuotaExceeded", "RateLimit"),
            ("OutputVideoSensitiveContentDetected", "ContentPolicy"),
            ("InternalServiceError", "ProviderInternal"),
        ] {
            let err = protocol
                .decode_result(&response(json!({
                    "status":"failed","error":{"code":code,"message":"provider rejected task"}
                })))
                .unwrap_err();
            assert_eq!(err.tag(), expected, "code {code} produced {err}");
            assert!(
                err.body.as_deref().is_some_and(|body| body.contains(code)),
                "failed error kept the provider body"
            );
        }
        assert_eq!(
            protocol
                .decode_result(&response(json!({"status":"cancelled","id":"job-c"})))
                .unwrap_err()
                .tag(),
            "InvalidRequest"
        );
        assert_eq!(
            protocol
                .decode_result(&response(json!({"status":"expired","id":"job-e"})))
                .unwrap_err()
                .tag(),
            "InvalidRequest"
        );
        assert_eq!(
            protocol
                .decode_result(&response(json!({"status":"succeeded","content":{}})))
                .unwrap_err()
                .tag(),
            "InvalidProviderOutput"
        );
    }
}
