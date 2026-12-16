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
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::route::auth::{self, Credential};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_model(base_url: Option<&str>) -> VideoModel {
        let mut dep = Deployment::new(
            auth::bearer(Credential::value("test")),
            base_url.map(String::from),
            None,
            None,
        );
        if dep.base_url.is_none() {
            dep.base_url = Some(DEFAULT_BASE_URL.into());
        }
        model("x-ai/grok-imagine-video-1.5-lite", &dep, None)
    }

    #[test]
    fn start_body_maps_frames_options_and_deep_merges_provider_options() {
        let mut req = VideoRequest::new(test_model(None), "A red balloon floats up");
        req.start = Some(crate::media::parse_data_url("data:image/png;base64,AQID").unwrap());
        req.end = Some(MediaAsset::url("https://example.test/last.png", None));
        req.duration = Some(6.0);
        req.aspect = Some("16:9".into());
        req.resolution = Some("4k".into());
        req.sound = Some(false);
        req.provider_options = json!({
            "provider": { "only": ["seed"], "options": { "seed": { "watermark": false } } },
            "seed": 7
        })
        .as_object()
        .cloned();

        let body = OpenRouterVideo.start_body(&req).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "x-ai/grok-imagine-video-1.5-lite",
                "prompt": "A red balloon floats up",
                "frame_images": [
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" }, "frame_type": "first_frame" },
                    { "type": "image_url", "image_url": { "url": "https://example.test/last.png" }, "frame_type": "last_frame" },
                ],
                "duration": 6,
                "aspect_ratio": "16:9",
                "resolution": "4K",
                "generate_audio": false,
                "provider": { "only": ["seed"], "options": { "seed": { "watermark": false } } },
                "seed": 7,
            })
        );
    }

    #[test]
    fn start_body_maps_references_and_drops_auto_aspect() {
        let mut req = VideoRequest::new(test_model(None), "x");
        req.aspect = Some("auto".into());
        req.references = vec![
            crate::media::parse_data_url("data:image/png;base64,AQID").unwrap(),
            MediaAsset::url("https://example.test/motion.mp4", Some("video/mp4".into())),
            MediaAsset::url("https://example.test/voice.mp3", Some("audio/mpeg".into())),
        ];
        let body = OpenRouterVideo.start_body(&req).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "x-ai/grok-imagine-video-1.5-lite",
                "prompt": "x",
                "input_references": [
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" } },
                    { "type": "video_url", "video_url": { "url": "https://example.test/motion.mp4" } },
                    { "type": "audio_url", "audio_url": { "url": "https://example.test/voice.mp3" } },
                ],
            })
        );
    }

    #[test]
    fn start_body_rejects_inline_video_and_audio_references() {
        let mut req = VideoRequest::new(test_model(None), "x");
        req.references = vec![MediaAsset::bytes(vec![0, 0, 0], Some("video/mp4"))];
        let err = OpenRouterVideo.start_body(&req).unwrap_err();
        assert!(matches!(&*err.kind, ErrorKind::UnsupportedOperation { .. }));
        assert!(
            err.message
                .contains("only takes reference video as http(s) URLs")
        );

        req.references = vec![MediaAsset::bytes(
            vec![0x49, 0x44, 0x33],
            Some("audio/mpeg"),
        )];
        let err = OpenRouterVideo.start_body(&req).unwrap_err();
        assert!(matches!(&*err.kind, ErrorKind::UnsupportedOperation { .. }));
        assert!(
            err.message
                .contains("only takes reference audio as http(s) URLs")
        );
    }

    #[test]
    fn status_and_terminal_result_errors_match_upstream() {
        for (raw, expected) in [
            ("pending", VideoState::Running),
            ("in_progress", VideoState::Running),
            ("completed", VideoState::Completed),
            ("failed", VideoState::Failed),
            ("cancelled", VideoState::Cancelled),
            ("expired", VideoState::Expired),
            ("warming_up", VideoState::Running),
        ] {
            let resp = MediaResponse {
                http: crate::error::HttpContext {
                    url: "https://openrouter.test/api/v1/videos/gen-1".into(),
                    status: 200,
                    headers: IndexMap::new(),
                },
                body: serde_json::to_vec(&json!({ "id": "gen-1", "status": raw }))
                    .unwrap()
                    .into(),
            };
            assert_eq!(
                OpenRouterVideo.decode_status(&resp).unwrap().state,
                expected
            );
        }

        let make_resp = |body: Value| MediaResponse {
            http: crate::error::HttpContext {
                url: "https://openrouter.test/api/v1/videos/gen-vid-1-abc".into(),
                status: 200,
                headers: IndexMap::new(),
            },
            body: serde_json::to_vec(&body).unwrap().into(),
        };

        let pending_err = OpenRouterVideo
            .decode_result_for_job(
                &make_resp(json!({ "id": "gen-vid-1-abc", "status": "in_progress" })),
                "gen-vid-1-abc",
            )
            .unwrap_err();
        assert!(matches!(
            &*pending_err.kind,
            ErrorKind::JobIncomplete {
                state: crate::error::JobState::Running,
                ..
            }
        ));
        assert!(pending_err.message.contains("has not finished"));

        let policy_err = OpenRouterVideo
            .decode_result_for_job(
                &make_resp(json!({ "id": "gen-vid-1-abc", "status": "failed", "error": "Content policy violation" })),
                "gen-vid-1-abc",
            )
            .unwrap_err();
        assert!(matches!(&*policy_err.kind, ErrorKind::ContentPolicy));
        assert_eq!(
            policy_err.message,
            "OpenRouter Video generation failed: Content policy violation"
        );

        let expired_err = OpenRouterVideo
            .decode_result_for_job(
                &make_resp(json!({ "id": "gen-vid-1-abc", "status": "expired", "error": "Job exceeded maximum time to live" })),
                "gen-vid-1-abc",
            )
            .unwrap_err();
        assert!(matches!(
            &*expired_err.kind,
            ErrorKind::JobIncomplete {
                state: crate::error::JobState::Expired,
                ..
            }
        ));
        assert_eq!(
            expired_err.message,
            "OpenRouter Video generation gen-vid-1-abc expired: Job exceeded maximum time to live"
        );
    }

    #[tokio::test]
    async fn end_to_end_credentials_same_origin_vs_external_cdn_and_no_cancel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_origin = format!("http://{addr}");
        let base_for_task = base_origin.clone();
        let handle = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let body = match (method, path) {
                    ("POST", "/api/v1/videos") => {
                        json!({ "id": "gen-vid-1-abc", "status": "pending" }).to_string()
                    }
                    ("GET", "/api/v1/videos/gen-vid-1-abc") => json!({
                        "id": "gen-vid-1-abc",
                        "generation_id": "gen-vid-1-abc",
                        "status": "completed",
                        "unsigned_urls": [format!("{base_for_task}/api/v1/videos/gen-vid-1-abc/content?index=0")],
                        "usage": { "cost": 0.03, "is_byok": false },
                        "expires_at": 1794633487
                    })
                    .to_string(),
                    ("GET", "/api/v1/videos/other") => json!({
                        "id": "other",
                        "status": "completed",
                        "unsigned_urls": ["https://cdn.example.test/video.mp4"],
                    })
                    .to_string(),
                    _ => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\n{}")
                            .await;
                        continue;
                    }
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });

        let base = format!("{base_origin}/api/v1");
        let m = test_model(Some(&base));
        let http = reqwest::Client::new();

        let started = start(&http, VideoRequest::new(m.clone(), "hi"))
            .await
            .unwrap();
        assert_eq!(started.id, "gen-vid-1-abc");

        let own = result(&http, &m, &started.id).await.unwrap();
        assert_eq!(own.videos.len(), 1);
        assert_eq!(
            own.videos[0].source,
            MediaSource::Url {
                url: format!("{}/videos/gen-vid-1-abc/content?index=0", base),
                media_type: Some("video/mp4".into()),
                expires_at: Some(1794633487000.0),
            }
        );
        assert_eq!(
            own.videos[0]
                .headers
                .as_ref()
                .and_then(|h| h.get("authorization"))
                .map(String::as_str),
            Some("Bearer test")
        );
        assert_eq!(
            own.provider_metadata.as_ref().unwrap()["openrouter"],
            json!({ "id": "gen-vid-1-abc", "generationId": "gen-vid-1-abc", "cost": 0.03, "isByok": false })
        );

        let external = result(&http, &m, "other").await.unwrap();
        assert!(external.videos[0].headers.is_none());

        let cancel_err = cancel(&http, &m, &started.id).await.unwrap_err();
        assert!(matches!(
            &*cancel_err.kind,
            ErrorKind::UnsupportedOperation { .. }
        ));

        handle.await.unwrap();
    }

    #[test]
    fn registry_builds_openrouter_video_model() {
        let mut settings = crate::json::Object::new();
        settings.insert("apiKey".into(), Value::Bool(false));
        let built = crate::providers::media::video_model(
            "@opencode/ai/providers/openrouter/videos",
            "x-ai/grok-imagine-video-1.5-lite",
            &settings,
        )
        .unwrap()
        .unwrap();
        assert_eq!(built.provider, "openrouter");
        assert_eq!(
            built.route.base_url.as_deref(),
            Some("https://openrouter.ai/api/v1")
        );
    }
}
