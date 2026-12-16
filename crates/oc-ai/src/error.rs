//! `AIError` and provider-failure classification (`packages/ai/src/schema/errors.ts`,
//! `packages/ai/src/provider-error.ts`).

use indexmap::IndexMap;
use serde::Serialize;
use std::fmt;

mod classify;
mod http;

pub use classify::{
    ProviderFailure, classify_provider_failure, is_context_overflow, is_media_limit,
    is_payload_too_large, provider_error_message,
};
pub use http::{http_failure, http_status_message, rate_limit_details, retry_after_ms};

/// `ProviderFailureClassification`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClassification {
    ContextOverflow,
    PayloadTooLarge,
    /// The request carries more images, PDFs, audio or video attachments than the provider allows (`media-limit`,
    /// v2.4.6 #68824).
    MediaLimit,
    /// The provider rejected reasoning state sent back to it, such as a thinking signature (`invalid-reasoning`).
    InvalidReasoning,
}

impl FailureClassification {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ContextOverflow => "context-overflow",
            Self::PayloadTooLarge => "payload-too-large",
            Self::MediaLimit => "media-limit",
            Self::InvalidReasoning => "invalid-reasoning",
        }
    }
}

/// `HttpContext`: response URL, status and (lower-cased) headers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HttpContext {
    pub url: String,
    pub status: u16,
    pub headers: IndexMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpRateLimitDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<IndexMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportType {
    Http,
    Websocket,
}

/// Which timeout budget fired (2.5.1 `TimeoutScope`): absent at the
/// transport layer when the underlying transport timed out on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeoutScope {
    Headers,
    Chunk,
    Total,
    Poll,
}

/// Why a text answer was cut off (2.5.1 `AnswerCutOff.stop`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CutOffStop {
    #[serde(rename = "output-limit")]
    OutputLimit,
    #[serde(rename = "content-filter")]
    ContentFilter,
}

/// The state of a job whose result was read before it could produce one
/// (`JobIncompleteError.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Running,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportOperation {
    Request,
    Read,
    Write,
}

/// Error reason, mirroring `AIErrorReason` tags.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tag")]
pub enum ErrorKind {
    InvalidRequest {
        #[serde(skip_serializing_if = "Option::is_none")]
        parameter: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<FailureClassification>,
    },
    UnsupportedOperation {
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    NoRoute {
        route: String,
        provider: String,
        model: String,
    },
    Authentication,
    RateLimit {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
        #[serde(rename = "rateLimit", skip_serializing_if = "Option::is_none")]
        rate_limit: Option<HttpRateLimitDetails>,
    },
    QuotaExceeded {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    ContentPolicy,
    ProviderInternal {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    Transport {
        transport: TransportType,
        operation: TransportOperation,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        recovery: Option<String>,
        /// Which timeout budget fired, when the timeout came from our own
        /// scoped executor (2.5.1); absent for transport-native timeouts.
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<TimeoutScope>,
    },
    InvalidProviderOutput {
        /// Only `"incomplete-stream"`.
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    UnknownProvider,
    /// The model stopped before finishing at its output limit or a content
    /// filter (2.5.1 `AnswerCutOff`); `ai.text` fails with this.
    AnswerCutOff {
        stop: CutOffStop,
        partial: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
        max_tokens: Option<f64>,
    },
    Timeout {
        #[serde(rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<f64>,
    },
    /// `result()` read a queued job that is still running, or was cancelled
    /// or expired, so it has no output (2.5.1 `JobIncomplete`).
    JobIncomplete {
        state: JobState,
        #[serde(rename = "jobId")]
        job_id: String,
    },
}

impl ErrorKind {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } => "InvalidRequest",
            Self::UnsupportedOperation { .. } => "UnsupportedOperation",
            Self::NoRoute { .. } => "NoRoute",
            Self::Authentication => "Authentication",
            Self::RateLimit { .. } => "RateLimit",
            Self::QuotaExceeded { .. } => "QuotaExceeded",
            Self::ContentPolicy => "ContentPolicy",
            Self::ProviderInternal { .. } => "ProviderInternal",
            Self::Transport { .. } => "Transport",
            Self::InvalidProviderOutput { .. } => "InvalidProviderOutput",
            Self::UnknownProvider => "UnknownProvider",
            Self::AnswerCutOff { .. } => "AnswerCutOff",
            Self::Timeout { .. } => "Timeout",
            Self::JobIncomplete { .. } => "JobIncomplete",
        }
    }
}

/// The single error type of this crate (`AIError` with its `reason`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AIError {
    #[serde(flatten)]
    pub kind: Box<ErrorKind>,
    pub message: String,
    /// Complete original response body or triggering event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<Box<HttpContext>>,
    /// Diagnostic rendering of the underlying cause.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

/// Alias used by the session runner.
pub type ProviderError = AIError;

impl fmt::Display for AIError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AIError {}

impl AIError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind: Box::new(kind),
            message: message.into(),
            body: None,
            http: None,
            cause: None,
        }
    }
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }
    pub fn with_http(mut self, http: Option<HttpContext>) -> Self {
        if self.http.is_none() {
            self.http = http.map(Box::new);
        }
        self
    }
    pub fn with_cause(mut self, cause: impl fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }
    /// Tags a transport error with the timeout budget that fired (2.5.1
    /// `TransportError.timeout`); a no-op for other kinds.
    pub fn with_timeout_scope(mut self, scope: TimeoutScope) -> Self {
        if let ErrorKind::Transport { timeout, .. } = &mut *self.kind {
            *timeout = Some(scope);
        }
        self
    }
    pub fn tag(&self) -> &'static str {
        self.kind.tag()
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(
            ErrorKind::InvalidRequest {
                parameter: None,
                classification: None,
            },
            message,
        )
    }
    pub fn unsupported(
        operation: &str,
        message: impl Into<String>,
        provider: Option<&str>,
        route: Option<&str>,
    ) -> Self {
        Self::new(
            ErrorKind::UnsupportedOperation {
                operation: operation.into(),
                provider: provider.map(Into::into),
                route: route.map(Into::into),
            },
            message,
        )
    }
    /// `eventError(route, message, body?)` → InvalidProviderOutput.
    pub fn invalid_output(route: &str, message: impl Into<String>) -> Self {
        Self::new(
            ErrorKind::InvalidProviderOutput {
                classification: None,
                route: Some(route.into()),
            },
            message,
        )
    }
    pub fn incomplete_stream(route: &str, message: impl Into<String>) -> Self {
        Self::new(
            ErrorKind::InvalidProviderOutput {
                classification: Some("incomplete-stream".into()),
                route: Some(route.into()),
            },
            message,
        )
    }
    pub fn authentication(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Authentication, message)
    }
    /// `AnswerCutOff` for a text answer cut off by the output limit or a
    /// content filter (2.5.1 `ai.text`).
    pub fn answer_cut_off(
        message: impl Into<String>,
        stop: CutOffStop,
        partial: String,
        raw: Option<String>,
        detail: Option<String>,
        max_tokens: Option<f64>,
    ) -> Self {
        Self::new(
            ErrorKind::AnswerCutOff {
                stop,
                partial,
                raw,
                detail,
                max_tokens,
            },
            message,
        )
    }
    /// `JobIncomplete` for a result read before the job could produce one.
    pub fn job_incomplete(
        message: impl Into<String>,
        state: JobState,
        job_id: impl Into<String>,
    ) -> Self {
        Self::new(
            ErrorKind::JobIncomplete {
                state,
                job_id: job_id.into(),
            },
            message,
        )
    }
    pub fn unknown_provider(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnknownProvider, message)
    }
    pub fn provider_internal(message: impl Into<String>) -> Self {
        Self::new(
            ErrorKind::ProviderInternal {
                retry_after_ms: None,
            },
            message,
        )
    }
    pub fn transport(
        operation: TransportOperation,
        message: impl Into<String>,
        code: Option<&str>,
        url: Option<&str>,
    ) -> Self {
        Self::new(
            ErrorKind::Transport {
                transport: TransportType::Http,
                operation,
                code: code.map(Into::into),
                url: url.map(Into::into),
                phase: None,
                delivery: None,
                recovery: None,
                timeout: None,
            },
            message,
        )
    }

    pub fn classification(&self) -> Option<FailureClassification> {
        match &*self.kind {
            ErrorKind::InvalidRequest { classification, .. } => *classification,
            _ => None,
        }
    }

    pub fn is_context_overflow(&self) -> bool {
        self.classification() == Some(FailureClassification::ContextOverflow)
    }

    /// `retryAfterMs` for `RateLimit` / `ProviderInternal` reasons (the ones retries wait for; a
    /// `QuotaExceeded` reason also carries it, for the session error).
    pub fn retry_after_ms(&self) -> Option<f64> {
        match &*self.kind {
            ErrorKind::RateLimit { retry_after_ms, .. }
            | ErrorKind::ProviderInternal { retry_after_ms } => *retry_after_ms,
            _ => None,
        }
    }

    /// `isRetryable(error)` (`provider-error.ts:81-112`).
    pub fn is_retryable(&self) -> bool {
        if let Some(http) = &self.http {
            match http.headers.get("x-should-retry").map(String::as_str) {
                Some("true") => return true,
                Some("false") => return false,
                _ => {}
            }
        }
        match &*self.kind {
            ErrorKind::RateLimit { .. } | ErrorKind::ProviderInternal { .. } => true,
            ErrorKind::Transport {
                delivery,
                operation,
                ..
            } => {
                delivery.as_deref() != Some("rejected")
                    && (delivery.as_deref() != Some("accepted")
                        || *operation == TransportOperation::Read)
            }
            ErrorKind::InvalidProviderOutput { classification, .. } => {
                classification.as_deref() == Some("incomplete-stream")
            }
            ErrorKind::UnknownProvider => true,
            // Explicit per upstream: a cut-off answer is never retryable.
            ErrorKind::AnswerCutOff { .. } => false,
            ErrorKind::JobIncomplete { .. } => false,
            _ => false,
        }
    }

    /// Interrupted stream: incomplete-stream output or a transport read failure.
    pub fn is_interrupted_stream(&self) -> bool {
        match &*self.kind {
            ErrorKind::InvalidProviderOutput { classification, .. } => {
                classification.as_deref() == Some("incomplete-stream")
            }
            ErrorKind::Transport { operation, .. } => *operation == TransportOperation::Read,
            _ => false,
        }
    }
}

/// `ProviderConfigurationError`: thrown while configuring a model, before any request exists.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderConfigurationError {
    pub provider: String,
    pub message: String,
}

impl ProviderConfigurationError {
    pub fn new(provider: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests;
