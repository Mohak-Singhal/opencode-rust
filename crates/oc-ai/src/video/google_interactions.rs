//! Google Interactions queued video generation (`protocols/google-interactions-video.ts`).

use super::*;
use crate::protocols::{gemini, google_interactions};
use crate::route::media::Failure;
use base64::Engine as _;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const DEFAULT_BASE_URL: &str = google_interactions::DEFAULT_BASE_URL;
pub const PATH: &str = "/interactions";

static ROUTE: Lazy<Identity> = Lazy::new(|| Identity {
    id: "google-interactions-video".into(),
    name: "Google Interactions Video".into(),
    provider: "google".into(),
});

pub struct GoogleInteractionsVideo;

#[derive(Debug, Deserialize)]
struct Content {
    #[serde(rename = "type")]
    kind: String,
    data: Option<String>,
    uri: Option<String>,
    mime_type: Option<String>,
    // reason: decoded to validate the response shape; the text is never read.
    #[allow(dead_code)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Step {
    #[serde(rename = "type")]
    kind: String,
    content: Option<Vec<Content>>,
}

#[derive(Debug, Deserialize, Serialize)]
struct InteractionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_input_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_output_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_thought_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_tokens: Option<f64>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct InteractionError {
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Interaction {
    id: String,
    status: String,
    model: Option<String>,
    steps: Option<Vec<Step>>,
    usage: Option<InteractionUsage>,
    errors: Option<Vec<InteractionError>>,
}

fn map_status(raw: &str) -> VideoStatus {
    // `incomplete` is terminal; result decoding checks whether a video came back.
    // `requires_action`, `requires_continuation`, and unknown statuses stay running.
    let (state, reason) = match raw {
        "completed" | "incomplete" => (VideoState::Completed, None),
        "failed" => (VideoState::Failed, Some(VideoFailureReason::Failed)),
        "cancelled" => (VideoState::Cancelled, Some(VideoFailureReason::Cancelled)),
        _ => (VideoState::Running, None),
    };
    VideoStatus {
        state,
        reason,
        progress: None,
        error: None,
    }
}

fn error_code(code: Option<&str>) -> Option<String> {
    let raw = code?;
    let last = raw.rsplit('/').next()?;
    let normalized = last.trim().to_ascii_uppercase().replace('-', "_");
    (!normalized.is_empty()).then_some(normalized)
}

fn failure_for(code: Option<&str>) -> Failure {
    match code {
        Some("INVALID_ARGUMENT" | "FAILED_PRECONDITION" | "OUT_OF_RANGE") => {
            Failure::InvalidRequest
        }
        Some("PERMISSION_DENIED" | "UNAUTHENTICATED") => Failure::Authentication,
        Some("RESOURCE_EXHAUSTED") => Failure::RateLimit,
        _ => Failure::ProviderInternal,
    }
}

fn is_content_blocked(code: &str) -> bool {
    code == "CONTENT_BLOCKED" || gemini::content_filtered(code)
}

fn task_hint(req: &VideoRequest) -> Option<&'static str> {
    let frames = req.start.is_some() || req.end.is_some();
    let references = !req.references.is_empty();
    if frames && !references {
        Some("image_to_video")
    } else if references && !frames {
        Some("reference_to_video")
    } else {
        None
    }
}

fn format_duration(seconds: f64) -> String {
    if seconds.is_finite() && seconds.fract() == 0.0 && seconds.abs() < 9.007_199_254_740_992e15 {
        format!("{}s", seconds as i64)
    } else {
        format!("{seconds}s")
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

fn interaction_path(id: &str) -> String {
    format!("{PATH}/{}", urlencoding(id))
}

impl VideoProtocol for GoogleInteractionsVideo {
    fn identity(&self) -> &Identity {
        &ROUTE
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.into()
    }

    fn start_body(&self, req: &VideoRequest) -> Result<Value, AIError> {
        if req.end.is_some() && req.start.is_none() {
            return Err(ROUTE.unsupported(
                "video.end",
                format!(
                    "{} reads a lone image as the start frame; send start too",
                    ROUTE.name
                ),
            ));
        }
        let mut input = Vec::new();
        for asset in req
            .start
            .iter()
            .chain(req.end.iter())
            .chain(req.references.iter())
        {
            input.push(google_interactions::media_content(asset)?);
        }
        input.push(json!({ "type": "text", "text": req.prompt }));

        let mut rf = Map::new();
        if let Some(aspect) = &req.aspect
            && aspect != "auto"
        {
            rf.insert("aspect_ratio".into(), json!(aspect));
        }
        if let Some(res) = &req.resolution {
            rf.insert("resolution".into(), json!(res.to_ascii_lowercase()));
        }
        if let Some(duration) = req.duration {
            rf.insert("duration".into(), json!(format_duration(duration)));
        }

        let mut base = Map::new();
        base.insert("model".into(), json!(req.model.id));
        base.insert("input".into(), Value::Array(input));
        base.insert("background".into(), json!(true));
        if !rf.is_empty() {
            let mut rf_obj = Map::new();
            rf_obj.insert("type".into(), json!("video"));
            rf_obj.extend(rf);
            base.insert("response_format".into(), Value::Object(rf_obj));
        }
        if let Some(task) = task_hint(req) {
            base.insert(
                "generation_config".into(),
                json!({ "video_config": { "task": task } }),
            );
        }
        let merged = merge_records(&[Some(&base), req.provider_options.as_ref()]).unwrap_or(base);
        Ok(Value::Object(merged))
    }

    fn decode_start(&self, response: &MediaResponse) -> Result<String, AIError> {
        let interaction: Interaction = ROUTE.decode_json(response)?;
        Ok(interaction.id)
    }

    fn status_path(&self, id: &str) -> String {
        interaction_path(id)
    }

    fn decode_status(&self, response: &MediaResponse) -> Result<VideoStatus, AIError> {
        let interaction: Interaction = ROUTE.decode_json(response)?;
        Ok(map_status(&interaction.status))
    }

    fn decode_result(&self, response: &MediaResponse) -> Result<VideoResult, AIError> {
        self.decode_result_for_job(response, "")
    }

    fn decode_result_for_job(
        &self,
        response: &MediaResponse,
        job_id: &str,
    ) -> Result<VideoResult, AIError> {
        let decoded: Interaction = ROUTE.decode_json(response)?;
        let token = if !job_id.is_empty() {
            job_id
        } else {
            &decoded.id
        };
        let status = map_status(&decoded.status);
        if matches!(status.state, VideoState::Running | VideoState::Queued) {
            return Err(ROUTE.pending(response, token));
        }
        let errors = decoded.errors.unwrap_or_default();
        let codes: Vec<String> = errors
            .iter()
            .filter_map(|e| error_code(e.code.as_deref()))
            .collect();
        let messages: Vec<&str> = errors
            .iter()
            .filter_map(|e| e.message.as_deref().map(str::trim))
            .filter(|s| !s.is_empty())
            .collect();

        if status.state == VideoState::Cancelled {
            return Err(ROUTE.ended_invalid(
                response,
                format!("{} interaction {token} was cancelled", ROUTE.name),
            ));
        }
        if status.state == VideoState::Failed {
            let code_part = if codes.is_empty() {
                String::new()
            } else {
                format!(" ({})", codes.join(", "))
            };
            let msg_part = if messages.is_empty() {
                String::new()
            } else {
                format!(": {}", messages.join("\n"))
            };
            let message = format!("{} generation failed{code_part}{msg_part}", ROUTE.name);
            if codes.iter().any(|c| is_content_blocked(c)) {
                return Err(ROUTE.content_policy(response, message));
            }
            return Err(ROUTE.failed(
                response,
                message,
                failure_for(codes.first().map(String::as_str)),
            ));
        }

        let mut videos = Vec::new();
        for step in decoded.steps.unwrap_or_default() {
            if step.kind != "model_output" {
                continue;
            }
            for content in step.content.unwrap_or_default() {
                if content.kind != "video" {
                    continue;
                }
                let media_type = content.mime_type.as_deref();
                if let Some(data) = content.data.as_deref().filter(|s| !s.is_empty()) {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data.trim())
                        .map_err(|e| {
                            ROUTE.invalid(
                                response,
                                format!("{} returned invalid base64 video data: {e}", ROUTE.name),
                            )
                        })?;
                    videos.push(MediaAsset::bytes(bytes, media_type));
                } else if let Some(uri) = content.uri {
                    videos.push(MediaAsset::reference("google", uri, content.mime_type));
                } else {
                    return Err(ROUTE.invalid(
                        response,
                        format!("{} returned a video without data or a URI", ROUTE.name),
                    ));
                }
            }
        }

        if videos.is_empty() {
            if codes.iter().any(|c| is_content_blocked(c)) {
                let msg_part = if messages.is_empty() {
                    String::new()
                } else {
                    format!(": {}", messages.join("\n"))
                };
                return Err(ROUTE.content_policy(
                    response,
                    format!("{} withheld the video{msg_part}", ROUTE.name),
                ));
            }
            return Err(ROUTE.invalid(
                response,
                format!("{} {} without a video", ROUTE.name, decoded.status),
            ));
        }

        let usage = decoded.usage.map(|u| {
            let mut details = Map::new();
            if let Some(thought) = u.total_thought_tokens {
                details.insert("reasoningTokens".into(), crate::json::num(thought));
            }
            if let Ok(google_raw) = serde_json::to_value(&u) {
                details.insert("google".into(), google_raw);
            }
            let mut obj = Map::new();
            obj.insert("type".into(), json!("tokens"));
            if let Some(v) = u.total_input_tokens {
                obj.insert("input".into(), crate::json::num(v));
            }
            if let Some(v) = u.total_output_tokens {
                obj.insert("output".into(), crate::json::num(v));
            }
            if let Some(v) = u.total_tokens {
                obj.insert("total".into(), crate::json::num(v));
            }
            obj.insert("details".into(), Value::Object(details));
            Value::Object(obj)
        });

        let mut google_meta = Map::new();
        google_meta.insert("interactionId".into(), json!(decoded.id));
        if let Some(m) = decoded.model {
            google_meta.insert("model".into(), json!(m));
        }
        google_meta.insert("status".into(), json!(decoded.status));
        let mut provider_metadata = Map::new();
        provider_metadata.insert("google".into(), Value::Object(google_meta));

        Ok(VideoResult {
            videos,
            usage,
            provider_metadata: Some(provider_metadata),
        })
    }

    fn cancel_path(&self, id: &str) -> Option<String> {
        Some(format!("{}/cancel", interaction_path(id)))
    }

    fn cancel_method(&self) -> &'static str {
        "POST"
    }
}

pub fn model(
    id: &str,
    deployment: &Deployment,
    provider_options: Option<crate::json::Object>,
) -> VideoModel {
    let protocol = Arc::new(GoogleInteractionsVideo);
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
    use crate::media::MediaSource;
    use crate::route::auth::{self, Credential};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_model(base_url: Option<&str>) -> VideoModel {
        let mut dep = Deployment::new(
            auth::header("x-goog-api-key", Credential::value("test")),
            base_url.map(String::from),
            None,
            None,
        );
        if dep.base_url.is_none() {
            dep.base_url = Some(DEFAULT_BASE_URL.into());
        }
        model("gemini-omni-1.2-flash", &dep, None)
    }

    #[test]
    fn start_body_maps_options_and_deep_merges_response_format() {
        let mut req = VideoRequest::new(test_model(None), "A balloon drifts upward");
        req.duration = Some(3.0);
        req.aspect = Some("9:16".into());
        req.resolution = Some("4K".into());
        req.sound = Some(true);
        req.provider_options = json!({
            "service_tier": "flex",
            "response_format": { "delivery": "uri" }
        })
        .as_object()
        .cloned();

        let body = GoogleInteractionsVideo.start_body(&req).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "gemini-omni-1.2-flash",
                "input": [{ "type": "text", "text": "A balloon drifts upward" }],
                "background": true,
                "response_format": {
                    "type": "video",
                    "aspect_ratio": "9:16",
                    "resolution": "4k",
                    "duration": "3s",
                    "delivery": "uri"
                },
                "service_tier": "flex"
            })
        );
    }

    #[test]
    fn start_body_pins_image_or_reference_tasks_and_rejects_lone_end_frame() {
        let mut req = VideoRequest::new(test_model(None), "Morph");
        req.start = Some(crate::media::parse_data_url("data:image/png;base64,AQID").unwrap());
        req.end = Some(MediaAsset::reference(
            "google",
            "https://generativelanguage.googleapis.com/v1beta/files/last",
            Some("image/jpeg".into()),
        ));
        let body = GoogleInteractionsVideo.start_body(&req).unwrap();
        assert_eq!(
            body["input"],
            json!([
                { "type": "image", "data": "AQID", "mime_type": "image/png" },
                { "type": "image", "uri": "https://generativelanguage.googleapis.com/v1beta/files/last", "mime_type": "image/jpeg" },
                { "type": "text", "text": "Morph" }
            ])
        );
        assert_eq!(
            body["generation_config"],
            json!({ "video_config": { "task": "image_to_video" } })
        );

        let mut refs_req = VideoRequest::new(test_model(None), "The cat plays");
        refs_req.references = vec![
            crate::media::parse_data_url("data:image/png;base64,AQID").unwrap(),
            MediaAsset::url("https://example.test/motion.mp4", Some("video/mp4".into())),
        ];
        let body = GoogleInteractionsVideo.start_body(&refs_req).unwrap();
        assert_eq!(
            body["generation_config"],
            json!({ "video_config": { "task": "reference_to_video" } })
        );

        let mut end_only = VideoRequest::new(test_model(None), "x");
        end_only.end = Some(crate::media::parse_data_url("data:image/png;base64,AQID").unwrap());
        let err = GoogleInteractionsVideo.start_body(&end_only).unwrap_err();
        assert!(matches!(
            &*err.kind,
            ErrorKind::UnsupportedOperation { operation, .. } if operation == "video.end"
        ));
    }

    #[test]
    fn status_and_result_decoding_match_upstream_cases() {
        for (raw, expected) in [
            ("in_progress", VideoState::Running),
            ("completed", VideoState::Completed),
            ("incomplete", VideoState::Completed),
            ("failed", VideoState::Failed),
            ("cancelled", VideoState::Cancelled),
            ("requires_action", VideoState::Running),
            ("constructor", VideoState::Running),
        ] {
            let resp = MediaResponse {
                http: crate::error::HttpContext {
                    url: "https://google.test/v1beta/interactions/v1_abc".into(),
                    status: 200,
                    headers: IndexMap::new(),
                },
                body: serde_json::to_vec(&json!({ "id": "v1_abc", "status": raw }))
                    .unwrap()
                    .into(),
            };
            assert_eq!(
                GoogleInteractionsVideo.decode_status(&resp).unwrap().state,
                expected
            );
        }

        let make_resp = |body: Value| MediaResponse {
            http: crate::error::HttpContext {
                url: "https://google.test/v1beta/interactions/v1_abc".into(),
                status: 200,
                headers: IndexMap::new(),
            },
            body: serde_json::to_vec(&body).unwrap().into(),
        };

        let inline = GoogleInteractionsVideo
            .decode_result_for_job(
                &make_resp(json!({
                    "id": "v1_abc",
                    "status": "completed",
                    "model": "gemini-omni-1.2-flash",
                    "usage": { "total_input_tokens": 17, "total_output_tokens": 5793, "total_thought_tokens": 361, "total_tokens": 6171 },
                    "steps": [
                        { "type": "user_input", "content": [{ "type": "text", "text": "x" }] },
                        { "type": "thought" },
                        { "type": "model_output", "content": [{ "type": "video", "mime_type": "video/mp4", "data": "AAAAIGZ0eXBpc29t" }] }
                    ]
                })),
                "v1_abc",
            )
            .unwrap();
        assert_eq!(inline.videos.len(), 1);
        assert_eq!(
            inline.videos[0].inline().unwrap().base64,
            "AAAAIGZ0eXBpc29t"
        );
        assert_eq!(
            inline.provider_metadata.unwrap()["google"],
            json!({ "interactionId": "v1_abc", "model": "gemini-omni-1.2-flash", "status": "completed" })
        );

        let files_ref = GoogleInteractionsVideo
            .decode_result_for_job(
                &make_resp(json!({
                    "id": "v1_abc",
                    "status": "completed",
                    "steps": [{
                        "type": "model_output",
                        "content": [{
                            "type": "video",
                            "mime_type": "video/mp4",
                            "uri": "https://generativelanguage.googleapis.com/v1beta/files/out:download?alt=media"
                        }]
                    }]
                })),
                "v1_abc",
            )
            .unwrap();
        assert_eq!(
            files_ref.videos[0].source,
            MediaSource::Ref {
                provider: "google".into(),
                id: "https://generativelanguage.googleapis.com/v1beta/files/out:download?alt=media"
                    .into(),
                media_type: Some("video/mp4".into()),
            }
        );

        let rate_err = GoogleInteractionsVideo
            .decode_result_for_job(
                &make_resp(json!({
                    "id": "v1_abc",
                    "status": "failed",
                    "errors": [{ "code": "resource-exhausted", "message": "Slow down." }]
                })),
                "v1_abc",
            )
            .unwrap_err();
        assert!(matches!(&*rate_err.kind, ErrorKind::RateLimit { .. }));
        assert_eq!(
            rate_err.message,
            "Google Interactions Video generation failed (RESOURCE_EXHAUSTED): Slow down."
        );

        let withheld_err = GoogleInteractionsVideo
            .decode_result_for_job(
                &make_resp(json!({
                    "id": "v1_abc",
                    "status": "completed",
                    "steps": [],
                    "errors": [{ "code": "PROHIBITED_CONTENT", "message": "No." }]
                })),
                "v1_abc",
            )
            .unwrap_err();
        assert!(matches!(&*withheld_err.kind, ErrorKind::ContentPolicy));
        assert_eq!(
            withheld_err.message,
            "Google Interactions Video withheld the video: No."
        );

        let incomplete_err = GoogleInteractionsVideo
            .decode_result_for_job(
                &make_resp(json!({ "id": "v1_abc", "status": "incomplete", "steps": [] })),
                "v1_abc",
            )
            .unwrap_err();
        assert!(matches!(
            &*incomplete_err.kind,
            ErrorKind::InvalidProviderOutput { .. }
        ));
        assert_eq!(
            incomplete_err.message,
            "Google Interactions Video incomplete without a video"
        );
    }

    #[tokio::test]
    async fn post_cancel_and_api_key_header_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = json!({ "id": "v1_abc", "status": "cancelled" }).to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes()).await;
            req
        });

        let base = format!("http://{addr}/v1beta");
        let m = test_model(Some(&base));
        let http = reqwest::Client::new();
        cancel(&http, &m, "v1_abc").await.unwrap();

        let captured = handle.await.unwrap();
        let first_line = captured.lines().next().unwrap_or("");
        assert!(first_line.starts_with("POST /v1beta/interactions/v1_abc/cancel "));
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("x-goog-api-key: test")
        );
    }

    #[test]
    fn registry_builds_google_video_model() {
        let mut settings = crate::json::Object::new();
        settings.insert("apiKey".into(), Value::String("goog-key".into()));
        let built = crate::providers::media::video_model(
            "@opencode/ai/providers/google/videos",
            "gemini-omni-1.2-flash",
            &settings,
        )
        .unwrap()
        .unwrap();
        assert_eq!(built.provider, "google");
        assert_eq!(built.route.base_url.as_deref(), Some(DEFAULT_BASE_URL));
    }
}
