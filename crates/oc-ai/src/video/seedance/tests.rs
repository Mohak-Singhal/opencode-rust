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
    ] {
        assert_eq!(
            protocol
                .decode_status(&response(json!({"status":wire})))
                .unwrap()
                .state,
            expected
        );
    }
    // An unrecognized state fails rather than reading as running, which
    // would poll until the deadline (2.5.1 status table behavior).
    for wire in ["paused", "constructor"] {
        let err = protocol
            .decode_status(&response(json!({"status":wire})))
            .unwrap_err();
        assert_eq!(err.tag(), "InvalidProviderOutput");
        assert!(
            err.message.contains("reported an unknown job status"),
            "{}",
            err.message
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
        "JobIncomplete"
    );
    let pending = response(json!({"status":"queued","id":"cgt-1"}));
    let err = protocol.decode_result(&pending).unwrap_err();
    assert_eq!(err.tag(), "JobIncomplete");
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
        assert_eq!(err.tag(), "JobIncomplete");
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
            "Seedance Video generation cgt-request-token was cancelled"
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
        "JobIncomplete"
    );
    assert_eq!(
        protocol
            .decode_result(&response(json!({"status":"expired","id":"job-e"})))
            .unwrap_err()
            .tag(),
        "JobIncomplete"
    );
    assert_eq!(
        protocol
            .decode_result(&response(json!({"status":"succeeded","content":{}})))
            .unwrap_err()
            .tag(),
        "InvalidProviderOutput"
    );
}
