//! HTTP failure helpers (`route/executor.ts`): `retry-after`, rate-limit headers and status messages.

use super::classify::{ProviderFailure, classify_provider_failure, provider_error_message, re};
use super::{AIError, HttpContext, HttpRateLimitDetails};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;

/// A non-negative whole number of milliseconds (`Math.min(MAX_SAFE_INTEGER, Math.max(0, Math.ceil(ms)))`).
fn clamp_retry_after_ms(millis: f64) -> f64 {
    millis.ceil().clamp(0.0, 9_007_199_254_740_991.0)
}

/// Parse `retry-after-ms` / `retry-after` (seconds or HTTP date) from lower-cased headers.
pub fn retry_after_ms(headers: &IndexMap<String, String>) -> Option<f64> {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.trim().parse::<f64>().ok())
        && ms.is_finite()
    {
        return Some(clamp_retry_after_ms(ms));
    }
    let value = headers.get("retry-after")?;
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.trim().parse::<f64>()
        && seconds.is_finite()
    {
        return Some(clamp_retry_after_ms(seconds * 1000.0));
    }
    if let Ok(date) = chrono::DateTime::parse_from_rfc2822(value.trim()) {
        let diff = date.timestamp_millis() - chrono::Utc::now().timestamp_millis();
        return Some(clamp_retry_after_ms(diff as f64));
    }
    None
}

static OPENAI_LIMIT: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-limit-(.+)$"));
static OPENAI_REMAINING: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-remaining-(.+)$"));
static OPENAI_RESET: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-reset-(.+)$"));
static ANTHROPIC_RL: Lazy<Regex> =
    Lazy::new(|| re(r"^anthropic-ratelimit-(.+)-(limit|remaining|reset)$"));

pub fn rate_limit_details(
    headers: &IndexMap<String, String>,
    retry_after: Option<f64>,
) -> Option<HttpRateLimitDetails> {
    let mut limit = IndexMap::new();
    let mut remaining = IndexMap::new();
    let mut reset = IndexMap::new();
    for (name, value) in headers {
        if let Some(c) = OPENAI_LIMIT.captures(name) {
            limit.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = OPENAI_REMAINING.captures(name) {
            remaining.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = OPENAI_RESET.captures(name) {
            reset.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = ANTHROPIC_RL.captures(name) {
            let target = match &c[2] {
                "limit" => &mut limit,
                "remaining" => &mut remaining,
                _ => &mut reset,
            };
            target.insert(c[1].to_string(), value.clone());
        }
    }
    if retry_after.is_none() && limit.is_empty() && remaining.is_empty() && reset.is_empty() {
        return None;
    }
    let opt = |m: IndexMap<String, String>| if m.is_empty() { None } else { Some(m) };
    Some(HttpRateLimitDetails {
        retry_after_ms: retry_after,
        limit: opt(limit),
        remaining: opt(remaining),
        reset: opt(reset),
    })
}

const MAX_BODY_CHARS: usize = 2000;
static HTML_START: Lazy<Regex> = Lazy::new(|| re(r"(?i)^<(?:!doctype|html)"));

/// `providerMessage(status, body)` for HTTP error responses.
pub fn http_status_message(status: u16, body: Option<&str>) -> String {
    let fallback = format!("Provider request failed with HTTP {status}");
    let text = body.map(str::trim).unwrap_or("");
    if let Some(message) = provider_error_message(text) {
        return message;
    }
    if text.is_empty() || HTML_START.is_match(text) {
        return fallback;
    }
    let chars: Vec<char> = text.chars().collect();
    // JS `slice` counts UTF-16 units; char count is a close approximation.
    if chars.len() > MAX_BODY_CHARS {
        format!(
            "{fallback}: {}…",
            chars[..MAX_BODY_CHARS].iter().collect::<String>()
        )
    } else {
        format!("{fallback}: {text}")
    }
}

/// `httpFailure`: classify a failed HTTP response.
pub fn http_failure(
    message: String,
    url: Option<&str>,
    status: Option<u16>,
    headers: &IndexMap<String, String>,
    body: Option<String>,
) -> AIError {
    let headers: IndexMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.to_lowercase(), v.clone()))
        .collect();
    let retry_after = retry_after_ms(&headers);
    let rate_limit = rate_limit_details(&headers, retry_after);
    let http = match (status, url) {
        (Some(status), Some(url)) => Some(HttpContext {
            url: url.to_string(),
            status,
            headers: headers.clone(),
        }),
        _ => None,
    };
    classify_provider_failure(ProviderFailure {
        message,
        status,
        raw_body: body,
        data: None,
        http,
        cause: None,
        retry_after_ms: retry_after,
        rate_limit,
    })
}
