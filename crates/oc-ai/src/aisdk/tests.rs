//! Unit tests for `crate::aisdk`.

use super::stream::StreamState;
use super::*;
use crate::media::{MediaAsset, MediaSource};
use crate::types::{
    ContentPart, FinishReason, LLMEvent, LLMRequest, MediaPart, Message, TextPart, ToolCallPart,
    ToolContent, ToolResultPart, ToolResultValue,
};

struct NoBridge;
impl AiSdkBridge for NoBridge {
    fn load(&self, _model: Value) -> BoxFuture<'static, Result<(), Option<String>>> {
        Box::pin(async { Ok(()) })
    }
    fn stream(&self, _call: StreamCall) -> BoxFuture<'static, Result<PartStream, BridgeError>> {
        Box::pin(async { Err(BridgeError::Host("none".into())) })
    }
}

fn info(package: &str) -> ModelInfo {
    let mut m = ModelInfo::default_for("fixture", "m1");
    m.package = Some(package.into());
    m.settings = Some(
        json!({ "baseURL": "http://x", "apiKey": "k", "custom": 1 })
            .as_object()
            .cloned()
            .unwrap(),
    );
    m
}

#[test]
fn route_shape() {
    let model = language_model(&info("aisdk:@ai-sdk/perplexity"), Arc::new(NoBridge));
    assert_eq!(model.route.id, "ai-sdk:@ai-sdk/perplexity");
    assert_eq!(
        model.route.provider_metadata_key.as_deref(),
        Some("perplexity")
    );
    assert_eq!(
        model.route.defaults.provider_options,
        Some(json!({ "custom": 1 }).as_object().cloned().unwrap())
    );
    assert!(bridge_of(&model).is_some());
    assert_eq!(
        provider_option_key("@ai-sdk/openai-compatible", "acme.chat"),
        "acme"
    );
    assert_eq!(provider_option_key("file:///x.js", "fx"), "fx");
}

#[test]
fn lowering() {
    let model = language_model(&info("aisdk:my-provider"), Arc::new(NoBridge));
    let mut request = LLMRequest::new(model)
        .system("sys a")
        .system("")
        .system("sys b");
    request.messages = vec![
        Message::user(vec![
            ContentPart::text("hi"),
            ContentPart::Media(MediaPart {
                media: Box::new(MediaAsset::from_source(MediaSource::Bytes {
                    data: vec![1, 2],
                    media_type: "image/png".into(),
                })),
                filename: Some("a.png".into()),
                cache: None,
                metadata: None,
                provider_metadata: None,
            }),
        ]),
        Message::assistant(vec![
            ContentPart::Text(TextPart {
                text: "ok".into(),
                cache: None,
                metadata: None,
                provider_metadata: None,
            }),
            ContentPart::ToolCall(ToolCallPart {
                id: "c1".into(),
                name: "read".into(),
                namespace: Some("ns".into()),
                input: json!({ "path": "x" }),
                provider_executed: None,
                cache: None,
                metadata: None,
                provider_metadata: None,
            }),
        ]),
        Message::tool(ToolResultPart {
            id: "c1".into(),
            name: "read".into(),
            namespace: Some("ns".into()),
            result: ToolResultValue::Content(vec![
                ToolContent::Text {
                    text: "body".into(),
                },
                ToolContent::File {
                    uri: "data:image/png;base64,AAA".into(),
                    mime: "image/png".into(),
                    name: None,
                },
            ]),
            provider_executed: None,
            cache: None,
            metadata: None,
            provider_metadata: None,
        }),
        Message::system("update"),
    ];
    request.provider_options = Some(json!({ "custom": 1 }).as_object().cloned().unwrap());
    let body = call_options(&request, "my-provider", "m1", "fixture").unwrap();
    assert_eq!(
        body["prompt"],
        json!([
            { "role": "system", "content": "sys a\n\nsys b" },
            { "role": "user", "content": [
                { "type": "text", "text": "hi" },
                { "type": "file", "mediaType": "image/png", "data": { "$bytes": "AQI=" }, "filename": "a.png" }
            ] },
            { "role": "assistant", "content": [
                { "type": "text", "text": "ok" },
                { "type": "tool-call", "toolCallId": "c1", "toolName": "ns_read", "input": { "path": "x" } }
            ] },
            { "role": "tool", "content": [
                { "type": "tool-result", "toolCallId": "c1", "toolName": "ns_read",
                  "output": { "type": "content", "value": [{ "type": "text", "text": "body" }] } }
            ] },
            { "role": "user", "content": [
                { "type": "text", "text": "Attached media from tool result:" },
                { "type": "file", "mediaType": "image/png", "data": "AAA" }
            ] },
            { "role": "user", "content": [{ "type": "text", "text": "<system-update>\nupdate\n</system-update>" }] }
        ])
    );
    assert_eq!(body["tools"], json!([]));
    assert_eq!(
        body["providerOptions"],
        json!({ "fixture": { "custom": 1 } })
    );
}

#[test]
fn stream_parts() {
    let mut state = StreamState::default();
    let mut events = vec![];
    for part in [
        json!({ "type": "stream-start", "warnings": [] }),
        json!({ "type": "reasoning-start", "id": "r" }),
        json!({ "type": "reasoning-delta", "id": "r", "delta": "think" }),
        json!({ "type": "text-delta", "id": "t", "delta": "he" }),
        json!({ "type": "text-delta", "id": "t", "delta": "llo" }),
        json!({ "type": "reasoning-end", "id": "r" }),
        json!({ "type": "text-end", "id": "t" }),
        json!({ "type": "text-end", "id": "t" }),
        json!({ "type": "tool-input-start", "id": "c", "toolName": "read" }),
        json!({ "type": "tool-input-delta", "id": "c", "delta": "{}" }),
        json!({ "type": "tool-input-end", "id": "c" }),
        json!({ "type": "tool-call", "toolCallId": "c", "toolName": "read", "input": "{\"a\":1}" }),
        json!({ "type": "tool-call", "toolCallId": "d", "toolName": "read", "input": "{oops" }),
        json!({ "type": "finish", "finishReason": { "unified": "other", "raw": "weird" },
                    "usage": { "inputTokens": { "total": 10, "noCache": 8, "cacheRead": 2 }, "outputTokens": { "total": 5, "reasoning": 1 } } }),
    ] {
        events.extend(state.events(&part).unwrap());
    }
    let names: Vec<&str> = events.iter().map(|e| e.type_name()).collect();
    assert_eq!(
        names,
        [
            "reasoning-start",
            "reasoning-delta",
            "text-start",
            "text-delta",
            "text-delta",
            "reasoning-end",
            "text-end",
            "tool-input-start",
            "tool-input-delta",
            "tool-input-end",
            "tool-call",
            "tool-input-error",
            "step-finish",
            "finish"
        ]
    );
    let LLMEvent::Finish { reason, usage, .. } = events.last().unwrap() else {
        panic!()
    };
    assert_eq!(reason.normalized, FinishReason::Unknown);
    assert_eq!(reason.raw.as_deref(), Some("weird"));
    let usage = usage.clone().unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.non_cached_input_tokens,
            usage.cache_read_input_tokens
        ),
        (Some(10), Some(8), Some(2))
    );
    assert_eq!(
        (
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.total_tokens
        ),
        (Some(5), Some(1), Some(15))
    );
    let err = state
        .events(&json!({ "type": "error", "error": { "kind": "unknown", "message": "boom" } }))
        .unwrap_err();
    assert_eq!(err.message, "boom");
}

#[test]
fn errors() {
    let api = error_from_shape(
        &json!({ "kind": "api", "message": "Too many", "url": "http://x/v1", "statusCode": 429,
                     "responseHeaders": { "Retry-After": "2" }, "isRetryable": true }),
        TransportOperation::Request,
    );
    assert_eq!(api.tag(), "RateLimit");
    assert_eq!(api.retry_after_ms(), Some(2000.0));
    let net = error_from_shape(
        &json!({ "kind": "network", "message": "fetch failed", "code": "ECONNREFUSED" }),
        TransportOperation::Request,
    );
    assert_eq!(net.tag(), "Transport");
    let retryable = error_from_shape(
        &json!({ "kind": "api", "message": "conn", "url": "http://x", "isRetryable": true }),
        TransportOperation::Read,
    );
    assert_eq!(retryable.tag(), "Transport");
}

// v2.4.6 #68388 (`aisdk.ts` toolMessage): audio and video tool files are lifted like images and PDFs.
#[test]
fn lifts_audio_and_video_tool_files() {
    let model = language_model(&info("aisdk:my-provider"), Arc::new(NoBridge));
    let mut request = LLMRequest::new(model);
    let file = |mime: &str, name: &str| ToolContent::File {
        uri: format!("data:{mime};base64,AAAA"),
        mime: mime.into(),
        name: Some(name.into()),
    };
    request.messages = vec![Message::tool(ToolResultPart {
        id: "c1".into(),
        name: "read".into(),
        namespace: None,
        result: ToolResultValue::Content(vec![
            file("audio/mp4", "clip.m4a"),
            file("video/webm", "clip.webm"),
            file("application/zip", "a.zip"),
        ]),
        provider_executed: None,
        cache: None,
        metadata: None,
        provider_metadata: None,
    })];
    let prompt = prompt(&request).unwrap();
    let lifted: Vec<&str> = prompt[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["mediaType"].as_str())
        .collect();
    assert_eq!(lifted, ["audio/mp4", "video/webm"]);
}
