//! Unit tests for `crate::error`.

use super::*;

fn classify(message: &str, status: Option<u16>, body: Option<&str>) -> AIError {
    classify_provider_failure(ProviderFailure {
        message: message.into(),
        status,
        raw_body: body.map(String::from),
        ..Default::default()
    })
}

/// Anthropic's refusal of a thinking block whose signature did not check out is `invalid-reasoning`, which is
/// what teaches the route to require signatures. Throttles and server failures stay throttles and failures.
#[test]
fn a_thinking_signature_refusal_is_invalid_reasoning() {
    let e = classify(
        "messages.1.content.0: Invalid `signature` in `thinking` block",
        Some(400),
        None,
    );
    assert_eq!(
        e.classification(),
        Some(FailureClassification::InvalidReasoning)
    );
    assert_eq!(e.classification().unwrap().as_str(), "invalid-reasoning");
    // A 429 is a throttle even when its wording matches.
    let throttled = classify("Invalid `signature` in `thinking` block", Some(429), None);
    assert_ne!(
        throttled.classification(),
        Some(FailureClassification::InvalidReasoning)
    );
    // Unrelated requests stay unclassified.
    assert_eq!(
        classify("bad request", Some(400), None).classification(),
        None
    );
}

#[test]
fn overflow_detection() {
    assert!(is_context_overflow(
        "prompt is too long: 210000 tokens > 200000 maximum"
    ));
    assert!(is_context_overflow(
        "This model's maximum context length is 128000 tokens"
    ));
    assert!(is_context_overflow("400 status code (no body)"));
    assert!(!is_context_overflow("Rate limit: too many tokens"));
    let e = classify("prompt is too long", Some(400), None);
    assert!(e.is_context_overflow());
    let e = classify(
        "x",
        Some(400),
        Some(r#"{"error":{"code":"context_length_exceeded","message":"x"}}"#),
    );
    assert!(e.is_context_overflow());
}

#[test]
fn status_classes() {
    assert_eq!(classify("bad key", Some(401), None).tag(), "Authentication");
    assert_eq!(classify("slow down", Some(429), None).tag(), "RateLimit");
    assert_eq!(
        classify(
            "You exceeded your current quota",
            Some(429),
            Some(r#"{"error":{"code":"insufficient_quota"}}"#)
        )
        .tag(),
        "QuotaExceeded"
    );
    assert_eq!(classify("boom", Some(500), None).tag(), "ProviderInternal");
    assert_eq!(
        classify(
            "Overloaded",
            None,
            Some(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#)
        )
        .tag(),
        "ProviderInternal"
    );
    assert_eq!(classify("nope", Some(404), None).tag(), "InvalidRequest");
    assert_eq!(classify("weird", None, None).tag(), "UnknownProvider");
    assert_eq!(
        classify("too big", Some(413), None).classification(),
        Some(FailureClassification::PayloadTooLarge)
    );
}

#[test]
fn retryable() {
    assert!(classify("x", Some(429), None).is_retryable());
    assert!(!classify("x", Some(401), None).is_retryable());
    assert!(AIError::incomplete_stream("r", "x").is_retryable());
}

#[test]
fn answer_cut_off_is_not_retryable_and_tags() {
    let limited = AIError::answer_cut_off(
        "cut",
        CutOffStop::OutputLimit,
        "partial text".into(),
        None,
        None,
        Some(100.0),
    );
    assert_eq!(limited.tag(), "AnswerCutOff");
    assert!(!limited.is_retryable());
    let filtered = AIError::answer_cut_off(
        "filtered",
        CutOffStop::ContentFilter,
        "partial".into(),
        None,
        Some("blocked".into()),
        None,
    );
    assert!(!filtered.is_retryable());
    let json = serde_json::to_value(&limited).unwrap();
    assert_eq!(json["_tag"], "AnswerCutOff");
    assert_eq!(json["stop"], "output-limit");
    assert_eq!(json["maxTokens"], 100.0);
    let scoped = limited.clone().with_timeout_scope(TimeoutScope::Chunk);
    // Not a transport error: the scope builder is a no-op.
    assert_eq!(scoped.tag(), "AnswerCutOff");
}

#[test]
fn error_messages() {
    assert_eq!(
        provider_error_message(r#"{"error":{"message":"boom"}}"#).as_deref(),
        Some("boom")
    );
    assert_eq!(
        http_status_message(500, Some("<html>bad</html>")),
        "Provider request failed with HTTP 500"
    );
    assert_eq!(
        http_status_message(500, Some("plain")),
        "Provider request failed with HTTP 500: plain"
    );
}

#[test]
fn rate_limit_headers() {
    let mut h = IndexMap::new();
    h.insert("retry-after".to_string(), "2".to_string());
    h.insert(
        "anthropic-ratelimit-requests-remaining".to_string(),
        "0".to_string(),
    );
    let d = rate_limit_details(&h, retry_after_ms(&h)).unwrap();
    assert_eq!(d.retry_after_ms, Some(2000.0));
    assert_eq!(d.remaining.unwrap().get("requests").unwrap(), "0");
}

#[test]
fn overflow_messages_added_in_2_1() {
    for message in [
        "Prompt exceeds max length",
        "The input is too long for the selected model.",
        "This text request is too large for the model's configured input limit.",
        "input is too long for requested model",
    ] {
        assert!(is_context_overflow(message), "{message}");
    }
}

#[test]
fn retry_after_is_a_clamped_whole_number() {
    let mut h = IndexMap::new();
    h.insert("Retry-After".to_string(), "1e20".to_string());
    let e = http_failure(
        "Huge retry-after".into(),
        Some("https://example.test"),
        Some(429),
        &h,
        None,
    );
    assert!(
        matches!(&*e.kind, ErrorKind::RateLimit { retry_after_ms: Some(ms), .. } if *ms == 9_007_199_254_740_991.0)
    );
    let mut h = IndexMap::new();
    h.insert("retry-after-ms".to_string(), "1500.2".to_string());
    assert_eq!(retry_after_ms(&h), Some(1501.0));
    h.insert("retry-after-ms".to_string(), "-5".to_string());
    assert_eq!(retry_after_ms(&h), Some(0.0));
}

#[test]
fn quota_exceeded_carries_retry_after() {
    let mut h = IndexMap::new();
    h.insert("retry-after".to_string(), "30".to_string());
    let body = r#"{"error":{"code":"insufficient_quota","message":"quota"}}"#;
    let e = http_failure(
        "quota".into(),
        Some("https://example.test"),
        Some(429),
        &h,
        Some(body.into()),
    );
    assert!(
        matches!(&*e.kind, ErrorKind::QuotaExceeded { retry_after_ms: Some(ms) } if *ms == 30_000.0)
    );
    assert_eq!(e.retry_after_ms(), None);
}
