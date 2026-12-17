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
