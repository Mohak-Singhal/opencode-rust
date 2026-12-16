//! `toSessionError` for provider errors (`core/session/to-session-error.ts`).

use oc_ai::{AIError, ErrorKind};
use oc_schema::types::{ErrorResponse, SessionError};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

const TOKEN_SHARING: &[(&str, &str)] = &[
    (
        "subscription_sharing_user_not_eligible",
        "ChatGPT token sharing isn't available for this account. Connect with an API key or choose another provider.",
    ),
    (
        "subscription_sharing_usage_limit_exceeded",
        "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
    ),
    (
        "subscription_sharing_workplace_individual_usage_limit_exceeded",
        "You've reached the usage limit your ChatGPT workspace admin set for you. Ask them to raise it in the OpenAI Admin Console.",
    ),
    (
        "subscription_sharing_usage_unavailable",
        "ChatGPT usage can't be checked right now. Try again later.",
    ),
    (
        "subscription_sharing_unsupported_capability",
        "This request uses a feature ChatGPT token sharing doesn't support. Remove the unsupported feature and try again.",
    ),
    (
        "subscription_sharing_route_not_supported",
        "ChatGPT token sharing doesn't support this API route. Check the configured endpoint and HTTP method.",
    ),
    (
        "subscription_sharing_invalid_user",
        "This ChatGPT connection is no longer valid. Reconnect to ChatGPT.",
    ),
    (
        "subscription_sharing_user_unavailable",
        "Your ChatGPT account is temporarily unavailable. Try again later.",
    ),
    (
        "chatpass_v2_scope_not_authorized",
        "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection.",
    ),
    (
        "chatpass_v2_invalid_authorization_context",
        "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection.",
    ),
];

/// `GoRefusal.decode`: only a 403 with a recognized Go refusal envelope is a Go access error.
fn go_refusal(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let Some(metadata) = value.get("metadata") else {
        return false;
    };
    let workspace = metadata
        .get("workspace")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reason = metadata
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    static WORKSPACE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"^(?:org|wrk)_[A-Za-z0-9_-]+$").expect("constant regex"));
    WORKSPACE.is_match(workspace)
        && matches!(reason, "none" | "upcoming" | "lapsed" | "paused" | "ended")
}

pub fn from_ai(e: &AIError) -> SessionError {
    let kind = match &*e.kind {
        ErrorKind::RateLimit { .. } => "provider.rate-limit",
        ErrorKind::Authentication => "provider.auth",
        ErrorKind::QuotaExceeded { .. } => "provider.quota",
        ErrorKind::ContentPolicy => "provider.content-filter",
        ErrorKind::Transport { .. } => "provider.transport",
        ErrorKind::ProviderInternal { .. } => "provider.internal",
        ErrorKind::InvalidProviderOutput { .. } => "provider.invalid-output",
        ErrorKind::InvalidRequest { .. } => "provider.invalid-request",
        ErrorKind::UnsupportedOperation { .. } => "provider.unsupported-operation",
        ErrorKind::NoRoute { .. } => "provider.no-route",
        ErrorKind::AnswerCutOff { stop, .. } => match stop {
            oc_ai::error::CutOffStop::ContentFilter => "provider.content-filter",
            oc_ai::error::CutOffStop::OutputLimit => "output-limit",
        },
        // A result read before the job could produce one maps to the
        // invalid-request session error (2.5.1 to-session-error.ts).
        ErrorKind::JobIncomplete { .. } => "provider.invalid-request",
        ErrorKind::UnknownProvider => "provider.unknown",
        ErrorKind::Timeout { .. } => "provider.timeout",
    };
    let message = e
        .body
        .as_deref()
        .and_then(|b| {
            TOKEN_SHARING
                .iter()
                .find(|(code, _)| b.contains(code))
                .map(|(_, m)| m.to_string())
        })
        .unwrap_or_else(|| e.message.clone());
    let retry_after_ms = match &*e.kind {
        ErrorKind::RateLimit { retry_after_ms, .. }
        | ErrorKind::QuotaExceeded { retry_after_ms }
        | ErrorKind::ProviderInternal { retry_after_ms } => retry_after_ms
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .map(|ms| ms.ceil() as u64),
        _ => None,
    };
    let error = SessionError {
        kind: kind.into(),
        message,
        status: e.http.as_ref().map(|h| h.status),
        response: e.body.clone().map(|body| ErrorResponse { body }),
        retry_after_ms,
    };
    let body = e.body.as_deref().unwrap_or_default();
    // ChatGPT's usage limit arrives in HTTP and stream errors alike, whatever their reason, so its code decides the type.
    if body.contains("subscription_sharing_usage_limit_exceeded") {
        return SessionError {
            kind: "provider.chatgpt-limit".into(),
            ..error
        };
    }
    if body.contains("subscription_sharing_workplace_individual_usage_limit_exceeded") {
        return SessionError {
            kind: "provider.chatgpt-workspace-limit".into(),
            ..error
        };
    }
    // Names the network as the problem, so a DNS outage doesn't read like a broken model or provider.
    if let ErrorKind::Transport { url, .. } = &*e.kind
        && crate::retry::is_unreachable(e)
    {
        let host = url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.host_str().map(String::from))
            .filter(|h| !h.is_empty());
        let host = host.as_deref().unwrap_or("the provider");
        return SessionError {
            message: format!(
                "Can't reach {host}. Check the network connection. ({})",
                e.message
            ),
            ..error
        };
    }
    // A Go refusal is an access/subscription state, not a generic provider-auth failure.
    if matches!(&*e.kind, ErrorKind::Authentication)
        && e.http.as_ref().is_some_and(|http| http.status == 403)
        && go_refusal(body)
    {
        return SessionError {
            kind: "provider.go-access".into(),
            ..error
        };
    }
    if !matches!(&*e.kind, ErrorKind::QuotaExceeded { .. }) {
        return error;
    }
    // The OpenCode free tier's quota error asks the user to connect a provider or subscribe.
    if body.contains("FreeUsageLimitError") {
        return SessionError {
            kind: "provider.free-limit".into(),
            message: FREE_USAGE_LIMIT_MESSAGE.into(),
            ..error
        };
    }
    // OpenCode Console names what a refusing budget covers, in its envelope's metadata or, for Google
    // clients, ErrorInfo.
    if body.contains("BudgetLimitError") {
        static COVERAGE_MODELS: Lazy<Regex> =
            Lazy::new(|| Regex::new(r#""coverage"\s*:\s*"models""#).expect("constant regex"));
        return if COVERAGE_MODELS.is_match(body) {
            SessionError {
                kind: "provider.model-budget-limit".into(),
                message: MODEL_BUDGET_LIMIT_MESSAGE.into(),
                ..error
            }
        } else {
            SessionError {
                kind: "provider.budget-limit".into(),
                message: BUDGET_LIMIT_MESSAGE.into(),
                ..error
            }
        };
    }
    // OpenCode Console names the Go limit that refused the request (5 hour, weekly or monthly) in its envelope's
    // metadata.
    if body.contains("GoUsageLimitError") {
        static LIMIT_NAME: Lazy<Regex> =
            Lazy::new(|| Regex::new(r#""limitName"\s*:\s*"([^"]+)""#).expect("constant regex"));
        let name = LIMIT_NAME
            .captures(body)
            .map(|c| format!("{} ", &c[1]))
            .unwrap_or_default();
        return SessionError {
            kind: "provider.go-limit".into(),
            message: format!(
                "OpenCode Go {name}usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going."
            ),
            ..error
        };
    }
    error
}

const FREE_USAGE_LIMIT_MESSAGE: &str = "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.";
const BUDGET_LIMIT_MESSAGE: &str =
    "Workspace usage limit reached. Model use is paused until the limit resets.";
const MODEL_BUDGET_LIMIT_MESSAGE: &str =
    "You've reached the spend limit for this model. Switch models to keep going.";

/// Generic fallback (`{type:"unknown", message}`).
pub fn unknown(e: &anyhow::Error) -> SessionError {
    if let Some(ai) = e.downcast_ref::<AIError>() {
        return from_ai(ai);
    }
    if let Some(step) = e.downcast_ref::<StepFailed>() {
        return step.0.clone();
    }
    SessionError::new("unknown", e.to_string())
}

/// `StepFailedError`
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}", .0.message)]
pub struct StepFailed(pub SessionError);

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use serde_json::json;

    fn ai(kind: ErrorKind, message: &str) -> AIError {
        AIError::new(kind, message)
    }

    #[test]
    fn answer_cut_off_session_types() {
        use oc_ai::error::CutOffStop;
        let limited = from_ai(&AIError::answer_cut_off(
            "cut",
            CutOffStop::OutputLimit,
            "part".into(),
            None,
            None,
            Some(10.0),
        ));
        assert_eq!(limited.kind, "output-limit");
        let filtered = from_ai(&AIError::answer_cut_off(
            "filtered",
            CutOffStop::ContentFilter,
            "part".into(),
            None,
            None,
            None,
        ));
        assert_eq!(filtered.kind, "provider.content-filter");
    }

    // session-error.test.ts: provider session errors carry `retryAfterMs` when the AI error has it.
    #[test]
    fn retry_after_on_provider_errors() {
        let json = |e: SessionError| serde_json::to_value(e).unwrap();
        assert_eq!(
            json(from_ai(&ai(
                ErrorKind::RateLimit {
                    retry_after_ms: Some(123.0),
                    rate_limit: None
                },
                "rate"
            ))),
            json!({"type": "provider.rate-limit", "message": "rate", "retryAfterMs": 123})
        );
        assert_eq!(
            json(from_ai(&ai(
                ErrorKind::QuotaExceeded {
                    retry_after_ms: Some(456.0)
                },
                "quota"
            ))),
            json!({"type": "provider.quota", "message": "quota", "retryAfterMs": 456})
        );
        assert_eq!(
            json(from_ai(&ai(
                ErrorKind::ProviderInternal {
                    retry_after_ms: Some(789.0)
                },
                "internal"
            ))),
            json!({"type": "provider.internal", "message": "internal", "retryAfterMs": 789})
        );
        assert_eq!(
            json(from_ai(&ai(ErrorKind::Authentication, "auth"))),
            json!({"type": "provider.auth", "message": "auth"})
        );
    }

    // "separates the free usage limit from paid rate limits, Go quota, and other providers' 429s"
    #[test]
    fn free_usage_limit() {
        let fail = |url: &str, body: serde_json::Value, retry_after: &str| {
            let mut headers = IndexMap::new();
            headers.insert("retry-after".to_string(), retry_after.to_string());
            oc_ai::error::http_failure(
                "Rate limit exceeded. Please try again later.".into(),
                Some(url),
                Some(429),
                &headers,
                Some(body.to_string()),
            )
        };
        let free_body = json!({"type": "error", "error": {"type": "FreeUsageLimitError", "message": "Rate limit exceeded. Please try again later."}});
        let free = fail(
            "https://opencode.ai/inference/openai/v1/chat/completions",
            free_body.clone(),
            "3600",
        );
        assert!(!free.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&free)).unwrap(),
            json!({
                "type": "provider.free-limit",
                "message": "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.",
                "status": 429,
                "response": {"body": free_body.to_string()},
                "retryAfterMs": 3_600_000,
            })
        );
        let paid = fail(
            "https://opencode.ai/inference/openai/v1/chat/completions",
            json!({"error": {"type": "server_error", "message": "Upstream request failed: Rate limit exceeded."}}),
            "45",
        );
        assert!(paid.is_retryable());
        let e = from_ai(&paid);
        assert_eq!(
            (e.kind.as_str(), e.retry_after_ms),
            ("provider.rate-limit", Some(45_000))
        );
        let go_body = json!({
            "type": "error",
            "error": {"type": "GoUsageLimitError", "message": "Go usage limit exceeded"},
            "metadata": {"workspace": "wrk_go_limit", "limitName": "5 hour"},
        });
        let go = fail(
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
            go_body.clone(),
            "120",
        );
        assert!(!go.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&go)).unwrap(),
            json!({
                "type": "provider.go-limit",
                "message": "OpenCode Go 5 hour usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.",
                "status": 429,
                "response": {"body": go_body.to_string()},
                "retryAfterMs": 120_000,
            })
        );
        let unnamed = fail(
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
            json!({"type": "error", "error": {"type": "GoUsageLimitError", "message": "Go usage limit exceeded"}}),
            "120",
        );
        assert_eq!(
            from_ai(&unnamed).message,
            "OpenCode Go usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going."
        );
        let credit = oc_ai::error::http_failure(
            "Credit limit exceeded.".into(),
            Some("https://opencode.ai/inference/openai/v1/chat/completions"),
            Some(402),
            &IndexMap::new(),
            Some(json!({"type": "error", "error": {"type": "CreditLimitExceeded", "message": "Credit limit exceeded."}}).to_string()),
        );
        assert_eq!(from_ai(&credit).kind, "provider.quota");
        let other = fail(
            "https://api.openai.com/v1/chat/completions",
            json!({"error": {"type": "rate_limit_error", "message": "Too many requests"}}),
            "10",
        );
        assert!(other.is_retryable());
        let e = from_ai(&other);
        assert_eq!(
            (e.kind.as_str(), e.retry_after_ms),
            ("provider.rate-limit", Some(10_000))
        );
    }

    // "tells a budget on the requested model from one pausing all model use"
    #[test]
    fn go_refusals_are_access_errors_only_for_valid_403_envelopes() {
        let refusal = json!({"metadata": {"workspace": "wrk_go_access", "reason": "ended"}});
        let error = AIError::new(ErrorKind::Authentication, "OpenCode Go subscription ended")
            .with_http(Some(oc_ai::error::HttpContext {
                url: "https://opencode.ai/inference/go/openai/v1/chat/completions".into(),
                status: 403,
                headers: IndexMap::new(),
            }))
            .with_body(refusal.to_string());
        let classified = from_ai(&error);
        assert_eq!(classified.kind, "provider.go-access");
        assert_eq!(classified.message, error.message);
        assert_eq!(classified.status, Some(403));

        for (status, body) in [
            (
                403,
                json!({"metadata": {"workspace": "wrk_go_access", "reason": "unknown"}}),
            ),
            (
                403,
                json!({"metadata": {"workspace": "other_workspace", "reason": "ended"}}),
            ),
            (401, refusal),
        ] {
            let invalid = AIError::new(ErrorKind::Authentication, "Authentication failed")
                .with_http(Some(oc_ai::error::HttpContext {
                    url: "https://opencode.ai/inference/go/openai/v1/chat/completions".into(),
                    status,
                    headers: IndexMap::new(),
                }))
                .with_body(body.to_string());
            assert_eq!(from_ai(&invalid).kind, "provider.auth");
        }
    }

    #[test]
    fn budget_limits() {
        let refuse = |body: &serde_json::Value| {
            oc_ai::error::http_failure(
                "A budget policy for this model has been reached.".into(),
                Some("https://opencode.ai/inference/openai/v1/chat/completions"),
                Some(429),
                &IndexMap::new(),
                Some(body.to_string()),
            )
        };
        let model_body = json!({
            "type": "error",
            "error": {"type": "BudgetLimitError", "message": "A budget policy for this model has been reached."},
            "metadata": {"coverage": "models", "resetsAt": "2026-11-01T00:00:00.000Z"},
        });
        let model = refuse(&model_body);
        assert!(!model.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&model)).unwrap(),
            json!({
                "type": "provider.model-budget-limit",
                "message": "You've reached the spend limit for this model. Switch models to keep going.",
                "status": 429,
                "response": {"body": model_body.to_string()},
            })
        );
        // Google clients get Google's envelope, with the same metadata in its ErrorInfo.
        let all = refuse(&json!({
            "error": {
                "code": 429,
                "status": "RESOURCE_EXHAUSTED",
                "message": "Policy budget exceeded",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "BudgetLimitError",
                    "domain": "opencode.ai",
                    "metadata": {"coverage": "all", "resetsAt": "2026-11-01T00:00:00.000Z"},
                }],
            }
        }));
        assert!(!all.is_retryable());
        let e = from_ai(&all);
        assert_eq!(e.kind, "provider.budget-limit");
        assert_eq!(
            e.message,
            "Workspace usage limit reached. Model use is paused until the limit resets."
        );
    }

    // "types the ChatGPT usage limit whichever way the failure arrives"
    #[test]
    fn chatgpt_limit() {
        let body = json!({"error": {"code": "subscription_sharing_usage_limit_exceeded", "message": "Limit"}}).to_string();
        for kind in [
            ErrorKind::RateLimit {
                retry_after_ms: None,
                rate_limit: None,
            },
            ErrorKind::UnknownProvider,
        ] {
            let mut error = AIError::new(kind, "Request failed");
            error.body = Some(body.clone());
            assert_eq!(
                serde_json::to_value(from_ai(&error)).unwrap(),
                json!({
                    "type": "provider.chatgpt-limit",
                    "message": "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
                    "response": {"body": body},
                })
            );
        }
    }

    // "types the ChatGPT workspace usage limit" (2.4.1) and "explains ChatGPT token-sharing failures".
    #[test]
    fn workspace_individual_limit() {
        let mut error = AIError::new(
            ErrorKind::RateLimit {
                retry_after_ms: None,
                rate_limit: None,
            },
            "Too many requests",
        );
        error.body = Some(json!({"error": {"code": "subscription_sharing_workplace_individual_usage_limit_exceeded", "message": "Limit"}}).to_string());
        let e = from_ai(&error);
        assert_eq!(e.kind, "provider.chatgpt-workspace-limit");
        assert!(e.message.contains("workspace admin"));
        assert_eq!(
            e.message,
            "You've reached the usage limit your ChatGPT workspace admin set for you. Ask them to raise it in the OpenAI Admin Console."
        );
        assert!(oc_ai::catalog::openai::token_sharing_forbids_retry(
            error.body.as_deref()
        ));
    }
}
