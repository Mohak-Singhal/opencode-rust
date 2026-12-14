//! v2.4.6 `fix(core): recover sessions from media count and payload-too-large errors` (#68824), provider side:
//! `classifyProviderFailure` reports media-count rejections as `media-limit` and explicit request-byte caps as
//! `payload-too-large` before context-overflow. Vectors are upstream's `packages/ai/test/provider-error.test.ts`.

use crate::error::{
    AIError, FailureClassification, ProviderFailure, classify_provider_failure, is_context_overflow,
};

fn classify(message: &str, status: Option<u16>, body: Option<&str>) -> AIError {
    classify_provider_failure(ProviderFailure {
        message: message.into(),
        status,
        raw_body: body.map(String::from),
        ..Default::default()
    })
}

#[test]
fn anthropic_request_too_large_is_payload_too_large() {
    let e = classify(
        r#"{"error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#,
        Some(400),
        None,
    );
    assert_eq!(e.tag(), "InvalidRequest");
    assert_eq!(
        e.classification(),
        Some(FailureClassification::PayloadTooLarge)
    );
    assert!(is_context_overflow("413 status code (no body)"));
}

#[test]
fn http_400_byte_limits_and_oversized_413_requests_are_payload_too_large() {
    let body = serde_json::json!({
        "error": {
            "type": "invalid_request_error",
            "code": "context_length_exceeded",
            "message": "Request bodies must be at most 64 MiB. Please reduce the length of the messages or attachments.",
        }
    })
    .to_string();
    let failures = [
        classify(
            "Upstream request failed: [invalid_request_error] decoded body exceeds 50331648 bytes",
            Some(400),
            None,
        ),
        classify(
            "The message size (30037042 bytes) exceeds 30.000MB limit.",
            Some(400),
            None,
        ),
        classify(
            "request body too large, must be less than 20MB",
            Some(400),
            None,
        ),
        classify("Request size exceeds the limit of 20MB", Some(400), None),
        classify(
            "Request bodies must be at most 64 MiB. Please reduce the length of the messages or attachments.",
            Some(413),
            Some(&body),
        ),
        classify("Request exceeds the maximum size", Some(400), None),
        // Groq's single-request 413 TPM cannot succeed by waiting.
        classify(
            "Request too large for model `qwen/qwen3.8-27b` on input tokens per minute (ITPM): Limit 7000, Requested 7362, please reduce your message size and try again.",
            Some(413),
            None,
        ),
    ];
    for e in &failures {
        assert_eq!(
            (e.tag(), e.classification()),
            (
                "InvalidRequest",
                Some(FailureClassification::PayloadTooLarge)
            ),
            "{}",
            e.message
        );
    }
}

#[test]
fn media_count_rejections_are_media_limit() {
    for message in [
        "Invalid data for image - reason too many images in request (max 32)",
        "Too many images in request: 35 > 30",
        "Upstream request failed: [invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request",
        "Total number of images exceeds the maximum allowed of 20.",
        "At most 8 image(s) may be provided in one prompt.",
        "Upstream request failed: [invalid_parameter] Image count exceeds limit: 101 (max: 100)",
        "Exceeded maximum number of images (50) allowed in the request.",
        "Upstream request failed: [invalid_request_error] .messages[24]: Too many images: max 600 images per request, got 601",
        "The request failed because the number of the input image (54) exceeds the limit (50).",
        "Upstream request failed: [bad_request] This turn adds 111 images; this model takes at most 4 new images per turn.",
        "Upstream request failed: [invalid_request_error] Too many PDFs in request: 6 > 3",
        "Upstream request failed: [too_many_videos] A request may include one video, earlier messages included.",
        "Too much media: 0 document pages + 102 images > 100",
        "too many images and documents: 104 + 1 > 100",
        "too much media",
    ] {
        let e = classify(message, Some(400), None);
        assert_eq!(
            (e.tag(), e.classification()),
            ("InvalidRequest", Some(FailureClassification::MediaLimit)),
            "{message}"
        );
    }
}

#[test]
fn single_file_and_generation_limits_are_not_media_limit() {
    for message in [
        "PDF has 501 pages, which exceeds the 100-page limit.",
        "Image total pixels exceeds maximum allowed size (5242880px), actual: 5529600px",
        "The image you provided requires 47628 patches after processing, exceeding the limit of 30000.",
        "messages.12.content.1.image.source.base64: image exceeds 10 MB maximum",
        "Image exceeds the maximum image size of 5MB",
        "image exceeds the maximum allowed image dimensions of 8000x8000 pixels",
        "The number of image tokens (9000) exceeds the maximum allowed",
        "too many PDF pages: max 100",
        "You've reached your image generation limit.",
        "You have reached your daily limit of 10 images.",
        "Model supports at most 8192 output tokens",
    ] {
        assert_ne!(
            classify(message, Some(400), None).classification(),
            Some(FailureClassification::MediaLimit),
            "{message}"
        );
    }
}

#[test]
fn media_limit_kind_name() {
    assert_eq!(FailureClassification::MediaLimit.as_str(), "media-limit");
}
