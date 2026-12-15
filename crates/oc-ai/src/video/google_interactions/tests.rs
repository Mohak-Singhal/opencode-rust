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
        ("requires_action", VideoState::Completed),
        ("idle", VideoState::Completed),
        ("budget_exceeded", VideoState::Completed),
        ("queued", VideoState::Running),
        ("requires_continuation", VideoState::Running),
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
