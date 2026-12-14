//! Provider-failure classification (`provider-error.ts`): message patterns, provider codes and [`classify_provider_failure`].

use super::{AIError, ErrorKind, FailureClassification, HttpContext, HttpRateLimitDetails};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

pub(super) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static OVERFLOW_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)prompt is too long",
        r"(?i)input is too long for (?:the )?(?:requested|selected) model",
        // OpenCode Go
        r"(?i)too large for the model'?s configured input limit",
        r"(?i)exceeded this model context window limit",
        r"(?i)exceeds the context window",
        r"(?i)exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
        r"(?i)input token count.*exceeds the maximum",
        r"(?i)number of input tokens exceeds maximum length",
        r"(?i)tokens in request more than max tokens allowed",
        r"(?i)maximum prompt length is \d+",
        r"(?i)reduce the length of the messages",
        r"(?i)requested input length \d+ exceeds maximum input length",
        r"(?i)maximum context length is \d+ tokens",
        r"(?i)exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
        r"(?i)input(?: \(\d+ tokens\))? is longer than the model'?s context length",
        r"(?i)exceeds the limit of \d+",
        r"(?i)exceeds the available context size",
        r"(?i)greater than the context length",
        r"(?i)`inputs` tokens \+ `max_new_tokens` must be <= \d+",
        r"(?i)context window exceeds limit",
        // LiteLLM's ContextWindowExceededError
        r"(?i)context window exceeded",
        r"(?i)exceeded model token limit",
        r"(?i)context[_ ]length[_ ]exceeded",
        r"(?i)context length is only \d+ tokens",
        r"(?i)input length.*exceeds.*context length",
        // Z.ai code 1261 arrives as `Prompt too long`, `Prompt exceeds max length` or `Prompt 超长`.
        r"(?i)prompt (?:too long|exceeds max length|超长)",
        r"(?i)too large for model with \d+ maximum context length",
        r"(?i)prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
        r"(?i)model_context_window_exceeded",
        r"(?i)range of input length should be",
        r"(?i)too many tokens",
        r"(?i)token limit exceeded",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static PAYLOAD_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)request entity too large",
        r"(?i)payload too large",
        r"(?i)request too large",
        r"(?i)\bdecoded body exceeds \d+ bytes\b",
        r"(?i)\brequest bodies must be at most \d+(?:\.\d+)?\s*(?:b|bytes|kb|kib|mb|mib|gb|gib)\b",
        r"(?i)\bmessage size \(\d+ bytes\) exceeds [\d.]+\s*mb limit\b",
        r"(?i)\brequest body(?: is)? too large\b",
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\bexceeds the body size limit\b",
        r"(?i)\brequest exceeds the maximum (?:size|number of bytes)\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static EXCLUSIONS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)^(throttling error|service unavailable):",
        r"(?i)rate limit",
        r"(?i)too many requests",
        // Request-body byte caps such as Z.ai's and Console's 64 MiB 413 are payload-too-large, not token overflow.
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\brequest bodies must be at most\b",
        r"(?i)max[_ ]tokens must be less than",
        // Bedrock phrases throttling as "Too many tokens[, per day], please wait..."; it is a 429 to retry.
        r"(?i)too many tokens(?: per day)?, please wait",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static NO_BODY: Lazy<Regex> = Lazy::new(|| re(r"(?i)^4(?:00|13)\s*(status code)?\s*\(no body\)"));

/// JS regex `.` does not match newlines; Rust's default `.` also excludes `\n` only. JS also excludes
/// `\r`, ` `, ` ` — irrelevant for the patterns used here.
pub fn is_context_overflow(message: &str) -> bool {
    !EXCLUSIONS.iter().any(|p| p.is_match(message))
        && (OVERFLOW_PATTERNS.iter().any(|p| p.is_match(message)) || NO_BODY.is_match(message))
}

pub fn is_payload_too_large(message: &str) -> bool {
    PAYLOAD_PATTERNS.iter().any(|p| p.is_match(message))
}

const MEDIA_LIMIT_CODES: &[&str] = &[
    "too_many_images",
    "too_many_videos",
    "too_many_pdfs",
    "too_many_audios",
];

/// `mediaLimitPatterns` (v2.4.6 `provider-error.ts:77-87`). They use JS negative lookaheads, so they run on
/// `fancy_regex` with the JS sources unchanged.
static MEDIA_LIMIT_PATTERNS: Lazy<Vec<fancy_regex::Regex>> = Lazy::new(|| {
    [
        r"(?i)\btoo many (?:images?|pdfs?|videos?|audios?|media files?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?))",
        r"(?i)\btoo much media\b",
        r"(?i)\b(?:image|pdf|video|audio) count exceeds (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\brequest contains \d+ (?:images?|pdfs?|videos?|audios?),?\s*exceeding (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\b(?:total )?number of (?:the )?(?:input )?(?:images?|pdfs?|videos?|audios?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?)).{0,20}\bexceeds?\b.{0,25}\b(?:max(?:imum)?|limit)\b",
        r"(?i)\bexceed(?:s|ed|ing) (?:the )?max(?:imum)? (?:allowed )?(?:number|count) of (?:images?|pdfs?|videos?|audios?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?))",
        r"(?i)\bat most \d+ (?:new )?(?:image|pdf|video|audio)(?:s|\(s\))?\b(?!\s*(?:pixels?|px|mb|mib|kb|kib|gb|gib|bytes?|pages?|tokens?))",
        r"(?i)\b(?:images?|pdfs?|videos?|audios?) exceed(?:s|ed)? the api limit\b",
        r"(?i)\ba request may include (?:one|\d+) (?:images?|pdfs?|videos?|audios?)\b",
    ]
    .iter()
    .map(|p| fancy_regex::Regex::new(p).expect("valid media-limit regex"))
    .collect()
});

/// `isMediaLimit` (v2.4.6 `provider-error.ts:107`).
pub fn is_media_limit(message: &str) -> bool {
    MEDIA_LIMIT_PATTERNS
        .iter()
        .any(|p| p.is_match(message).unwrap_or(false))
}

const QUOTA_CODES: &[&str] = &[
    "insufficient_quota",
    "usage_not_included",
    "billing_error",
    "gousagelimiterror",
    "budgetlimiterror",
    "freeusagelimiterror",
    "creditlimitexceeded",
];
const AUTH_CODES: &[&str] = &[
    "authentication_error",
    "permission_error",
    "permission_denied",
    "api_key_invalid",
];
const SERVER_CODES: &[&str] = &[
    "api_error",
    "internal_error",
    "internalserverexception",
    "modelstreamerrorexception",
    "overloaded_error",
    "server_error",
    "server_is_overloaded",
    "slow_down",
    "serviceunavailableexception",
];
const INVALID_REQUEST_CODES: &[&str] = &[
    "model_not_found",
    "invalid_prompt",
    "invalid_request",
    "invalid_request_error",
    "validationexception",
];
const CONTENT_POLICY_CODES: &[&str] = &[
    "content_filter",
    "content_moderation",
    "responsibleaipolicyviolation",
    "content_policy_violation",
    "image_content_policy_violation",
    // OpenAI's cybersecurity safeguard, as an HTTP 400 or a mid-stream error frame.
    "cyber_policy",
    "refusal",
    "datainspectionfailed",
    "moderation_blocked",
    // Gemini Decisions rejects blocked input with these `error.code` strings on a 400.
    "safety",
    "prohibited_content",
    "blocklist",
    "image_safety",
    "content_blocked",
];

static GATEWAY_CODE_LABEL: Lazy<Regex> = Lazy::new(|| re(r"^[^:\n]+: \[([A-Za-z0-9_.-]+)\]"));
static AUTH_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)incorrect api key provided"));
static RATE_LIMIT_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)rate increased too quickly|rate[-_\s]?limit|too[_\s]?many[_\s]?requests")
});
// Upstream: `/insufficient[-_\s]?(?:quota|balance)|(?<!token_)quota[-_\s]?exceeded|...|(?<!rate[-_\s]?)limit
// exhausted|.../i`. The `regex` crate has no look-behind, so `quota exceeded` and `limit exhausted` are matched on
// their own and rejected after `token_` (Cerebras's per-minute throttle `token_quota_exceeded` is a rate limit) and
// after `rate` (an exhausted request rate limit stays retryable, #59816).
static QUOTA_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(
        r"(?i)insufficient[-_\s]?(?:quota|balance)|budget exceeded|usage limit|package has expired|plan does not yet include",
    )
});
static QUOTA_EXCEEDED_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)quota[-_\s]?exceeded"));
static LIMIT_EXHAUSTED_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)limit exhausted"));
static RATE_BEFORE: Lazy<Regex> = Lazy::new(|| re(r"(?i)rate[-_\s]?$"));

fn quota_text(text: &str) -> bool {
    QUOTA_TEXT.is_match(text)
        || QUOTA_EXCEEDED_TEXT.find_iter(text).any(|m| {
            let before = &text.as_bytes()[..m.start()];
            !(before.len() >= 6 && before[before.len() - 6..].eq_ignore_ascii_case(b"token_"))
        })
        || LIMIT_EXHAUSTED_TEXT
            .find_iter(text)
            .any(|m| !RATE_BEFORE.is_match(&text[..m.start()]))
}
/// `THINKING_SIGNATURE_TEXT`: Anthropic's refusal of a thinking block whose signature did not check out.
static THINKING_SIGNATURE_TEXT: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)invalid \W?signature\W? in \W?thinking\W? block"));
static CONTENT_POLICY_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(
        r"(?i)violating our usage policy|blocked by content filtering policy|content[-_\s]?policy|rejected (?:as a result of our|by the) safety system|detected potentially unsafe or sensitive content|rejected in accordance with our terms of use",
    )
});
static SERVER_ERROR_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(
        r"(?i)\b(?:try again|(?:please |you can )?retry (?:the |this |your )?request|try (?:the |this |your )?request again|(?:currently |temporarily )?at capacity|overloaded|temporarily unavailable|service[-_\s]?unavailable|(?:server|internal)[-_\s]?error|server (?:is )?busy|provider returned (?:an )?error|resource[-_\s]?exhausted|upstream (?:connect|connection|request)|request buffer limit while retrying upstream)\b",
    )
});

/// Input to [`classify_provider_failure`] (`ProviderFailure`).
#[derive(Debug, Clone, Default)]
pub struct ProviderFailure {
    pub message: String,
    pub status: Option<u16>,
    pub raw_body: Option<String>,
    pub data: Option<Value>,
    pub http: Option<HttpContext>,
    pub cause: Option<String>,
    pub retry_after_ms: Option<f64>,
    pub rate_limit: Option<HttpRateLimitDetails>,
}

impl ProviderFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Default::default()
        }
    }
    pub fn status(mut self, status: Option<u16>) -> Self {
        self.status = status;
        self
    }
    pub fn raw_body(mut self, body: impl Into<String>) -> Self {
        self.raw_body = Some(body.into());
        self
    }
}

fn as_obj(v: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    v.and_then(|v| v.as_object())
}

fn provider_codes_value(decoded: &Value) -> Vec<String> {
    let Some(obj) = decoded.as_object() else {
        return vec![];
    };
    let error = as_obj(obj.get("error"));
    let inner = error.and_then(|e| as_obj(e.get("innererror")));
    let metadata = error.and_then(|e| as_obj(e.get("metadata")));
    let response = as_obj(obj.get("response"));
    let response_error = response.and_then(|r| as_obj(r.get("error")));
    let exception = as_obj(obj.get("exception"));
    let mut out: Vec<String> = obj
        .get("code")
        .and_then(Value::as_str)
        .map(String::from)
        .into_iter()
        .collect();
    out.extend(aws_error_type(obj.get("__type")));
    out.extend(aws_error_type(obj.get("code")));
    let mut values: Vec<Option<&Value>> = vec![
        obj.get("error_type"),
        error.and_then(|e| e.get("code")),
        error.and_then(|e| e.get("type")),
        error.and_then(|e| e.get("status")),
        error.and_then(|e| e.get("error_type")),
    ];
    if let Some(details) = error
        .and_then(|e| e.get("details"))
        .and_then(Value::as_array)
    {
        for detail in details {
            values.push(detail.as_object().and_then(|d| d.get("reason")));
        }
    }
    values.push(inner.and_then(|i| i.get("code")));
    values.push(metadata.and_then(|m| m.get("error_type")));
    values.push(response_error.and_then(|r| r.get("code")));
    values.push(response.and_then(|r| r.get("error_type")));
    values.push(exception.and_then(|e| e.get("type")));
    out.extend(
        values
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from)),
    );
    out
}

/// `awsErrorType`: AWS restJson1 reports the modeled error in `X-Amzn-Errortype`, `__type` or `code`, possibly
/// namespaced (`ns#Name`) or suffixed (`Name:uri`). Keep the shape name only.
fn aws_error_type(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(aws_error_type_str)
}

fn aws_error_type_str(value: &str) -> String {
    let head = value.split(':').next().unwrap_or_default();
    match head.find('#') {
        Some(i) => head[i + 1..].to_string(),
        None => head.to_string(),
    }
}

fn provider_codes_str(text: &str) -> Vec<String> {
    match serde_json::from_str::<Value>(text) {
        Ok(v) => provider_codes_value(&v),
        Err(_) => vec![],
    }
}

/// `classifyProviderFailure` (`provider-error.ts`).
pub fn classify_provider_failure(input: ProviderFailure) -> AIError {
    let body = input.raw_body.clone().unwrap_or_default();
    let mut codes: Vec<String> = Vec::new();
    if let Some(data) = &input.data {
        match data {
            Value::String(s) => codes.extend(provider_codes_str(s)),
            other => codes.extend(provider_codes_value(other)),
        }
    }
    codes.extend(provider_codes_str(&body));
    codes.extend(provider_codes_str(&input.message));
    if let Some(cap) = GATEWAY_CODE_LABEL.captures(&input.message) {
        codes.push(cap[1].to_string());
    }
    if let Some(kind) = input
        .http
        .as_ref()
        .and_then(|h| h.headers.get("x-amzn-errortype"))
    {
        codes.push(aws_error_type_str(kind));
    }
    let codes: Vec<String> = codes.into_iter().map(|c| c.to_lowercase()).collect();
    let has = |set: &[&str]| codes.iter().any(|c| set.contains(&c.as_str()));
    let text = [input.message.as_str(), body.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let status = input.status;
    let client_scoped = status.map(|s| (400..500).contains(&s)).unwrap_or(true);

    let make = |kind: ErrorKind| AIError {
        kind: Box::new(kind),
        message: input.message.clone(),
        body: input.raw_body.clone(),
        http: input.http.clone().map(Box::new),
        cause: input.cause.clone(),
    };

    // v2.4.6 `provider-error.ts:257-273`: media counts first, then explicit byte-size failures, both before
    // context-overflow, so gateways that wrap a body cap in `context_length_exceeded` or `request_too_large` trim
    // inline media before falling back to compaction.
    let throttling = codes.iter().any(|c| c == "throttlingexception");
    let media_status = matches!(status, None | Some(400) | Some(413) | Some(422));
    if media_status && !throttling && (has(MEDIA_LIMIT_CODES) || is_media_limit(&text)) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::MediaLimit),
        });
    }
    if status != Some(429)
        && !throttling
        && (codes.iter().any(|c| c == "request_too_large") || is_payload_too_large(&text))
    {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::PayloadTooLarge),
        });
    }
    if client_scoped
        && (codes.iter().any(|c| c == "context_length_exceeded" || c == "model_context_window_exceeded")
            // 429 bodies are throttles even when their wording matches an overflow phrase (Cerebras's
            // "too many tokens processed"); text matching stays on for 4xx and statusless stream errors.
            || (status != Some(429) && !codes.iter().any(|c| c == "throttlingexception") && is_context_overflow(&text)))
    {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::ContextOverflow),
        });
    }
    // A bare 413 stays below context-overflow so Workers AI token 413s still classify as context-overflow.
    if status == Some(413) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::PayloadTooLarge),
        });
    }
    if client_scoped && status != Some(429) && THINKING_SIGNATURE_TEXT.is_match(&input.message) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::InvalidReasoning),
        });
    }
    if has(CONTENT_POLICY_CODES) || (client_scoped && CONTENT_POLICY_TEXT.is_match(&input.message))
    {
        return make(ErrorKind::ContentPolicy);
    }
    if status == Some(402) || has(QUOTA_CODES) || (status == Some(429) && quota_text(&text)) {
        return make(ErrorKind::QuotaExceeded {
            retry_after_ms: input.retry_after_ms,
        });
    }
    if status == Some(401)
        || status == Some(403)
        || has(AUTH_CODES)
        || (status == Some(400) && AUTH_TEXT.is_match(&text))
    {
        return make(ErrorKind::Authentication);
    }
    if status == Some(429)
        || codes.iter().any(|c| {
            c.contains("rate_limit") || c == "too_many_requests" || c == "throttlingexception"
        })
        || RATE_LIMIT_TEXT.is_match(&text)
    {
        return make(ErrorKind::RateLimit {
            retry_after_ms: input.retry_after_ms,
            rate_limit: input.rate_limit.clone(),
        });
    }
    let below_400 = status.map(|s| s < 400).unwrap_or(true);
    if status == Some(408)
        || status == Some(409)
        || status.map(|s| s >= 500).unwrap_or(false)
        || (below_400
            && ((!has(INVALID_REQUEST_CODES) && SERVER_ERROR_TEXT.is_match(&text))
                || codes.iter().any(|c| {
                    SERVER_CODES.contains(&c.as_str())
                        || c.contains("exhausted")
                        || c.contains("unavailable")
                })))
    {
        return make(ErrorKind::ProviderInternal {
            retry_after_ms: input.retry_after_ms,
        });
    }
    if has(INVALID_REQUEST_CODES) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: None,
        });
    }
    if status.map(|s| (400..500).contains(&s)).unwrap_or(false) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: None,
        });
    }
    make(ErrorKind::UnknownProvider)
}

fn non_blank(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| s.chars().any(|c| !c.is_whitespace()))
        .map(String::from)
}

/// `providerErrorMessage(body)`: the human-readable message in common error body layouts.
pub fn provider_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let obj = value.as_object()?;
    if let Some(m) = obj
        .get("error")
        .and_then(|e| e.as_object())
        .and_then(|e| non_blank(e.get("message")))
    {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("error")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("message")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("Message")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("detail")) {
        return Some(m);
    }
    if let Some(first) = obj
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        && let Some(m) = first.as_object().and_then(|f| non_blank(f.get("message")))
    {
        return Some(m);
    }
    None
}
