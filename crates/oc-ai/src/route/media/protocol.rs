//! Media protocol plumbing: responses, failure classes, route identity and request checks.

use crate::error::{AIError, ErrorKind, HttpContext};
use bytes::Bytes;
use futures::Stream;
use serde::de::DeserializeOwned;
use std::pin::Pin;

/// A read response: HTTP context and the whole body.
#[derive(Debug, Clone)]
pub struct MediaResponse {
    pub http: HttpContext,
    pub body: Bytes,
}

/// A successful media response whose body is delivered as network chunks instead of being buffered.
pub struct MediaStreamResponse {
    pub http: HttpContext,
    pub body: Pin<Box<dyn Stream<Item = Result<Bytes, AIError>> + Send>>,
}

impl MediaResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.http
            .headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// The failure classes a provider can report for a failed generation (`MediaProtocol.Failure`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    InvalidRequest,
    Authentication,
    RateLimit,
    ProviderInternal,
}

/// One protocol's route id, display name and provider, with the decoders and errors that carry them
/// (`MediaProtocol.identity`).
#[derive(Debug, Clone)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub provider: String,
}

impl Identity {
    pub fn new(id: &str, name: &str, provider: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            provider: provider.into(),
        }
    }

    /// `output.invalid`: a malformed provider document, keeping the body and HTTP context.
    pub fn invalid(&self, response: &MediaResponse, message: impl Into<String>) -> AIError {
        let mut e = AIError::invalid_output(&self.id, message);
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// `frameError`: an invalid document or frame, with the frame as the body and no HTTP context.
    pub fn frame_error(&self, message: impl Into<String>, body: Option<String>) -> AIError {
        let mut e = AIError::invalid_output(&self.id, message);
        e.body = body;
        e
    }

    /// `output.ended("failed", message, failure)`.
    pub fn failed(
        &self,
        response: &MediaResponse,
        message: impl Into<String>,
        failure: Failure,
    ) -> AIError {
        let kind = match failure {
            Failure::InvalidRequest => ErrorKind::InvalidRequest {
                parameter: None,
                classification: None,
            },
            Failure::Authentication => ErrorKind::Authentication,
            Failure::RateLimit => ErrorKind::RateLimit {
                retry_after_ms: None,
                rate_limit: None,
            },
            Failure::ProviderInternal => ErrorKind::ProviderInternal {
                retry_after_ms: None,
            },
        };
        let mut e = AIError::new(kind, message);
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// `output.contentPolicy`.
    pub fn content_policy(&self, response: &MediaResponse, message: impl Into<String>) -> AIError {
        let mut e = AIError::new(ErrorKind::ContentPolicy, message);
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// `output.pending(id)`: `result()` read before generation finished.
    pub fn pending(&self, response: &MediaResponse, id: &str) -> AIError {
        let mut e = AIError::invalid_request(format!(
            "{} generation {} has not finished; await it before reading the result",
            self.name, id
        ));
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// `output.ended("cancelled" | "expired", message)`: non-failed terminal error.
    pub fn ended_invalid(&self, response: &MediaResponse, message: impl Into<String>) -> AIError {
        let mut e = AIError::invalid_request(message);
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// A `QuotaExceeded` failure carrying the response.
    pub fn quota_exceeded(&self, response: &MediaResponse, message: impl Into<String>) -> AIError {
        let mut e = AIError::new(
            ErrorKind::QuotaExceeded {
                retry_after_ms: None,
            },
            message,
        );
        e.body = Some(response.text());
        e.http = Some(Box::new(response.http.clone()));
        e
    }

    /// `route.unsupported(operation, message)`.
    pub fn unsupported(&self, operation: &str, message: impl Into<String>) -> AIError {
        AIError::unsupported(operation, message, Some(&self.provider), Some(&self.id))
    }

    /// `decodeJson(schema)`: parse the body; a failure keeps the raw body (`<name> returned an invalid response`).
    pub fn decode_json<T: DeserializeOwned>(&self, response: &MediaResponse) -> Result<T, AIError> {
        serde_json::from_slice::<T>(&response.body).map_err(|e| {
            let mut error = self.invalid(
                response,
                format!("{} returned an invalid response", self.name),
            );
            error.cause = Some(e.to_string());
            error
        })
    }
}

/// `ProviderShared.invalidRequest`.
pub fn invalid_request(message: impl Into<String>) -> AIError {
    AIError::invalid_request(message)
}

/// `rejectUnsupported`: a present field the protocol declared unsupported fails typed. `present` lists the
/// request's set common fields in declaration order.
pub fn reject_unsupported(route: &str, provider: &str, present: &[&str]) -> Result<(), AIError> {
    if present.is_empty() {
        return Ok(());
    }
    Err(AIError::unsupported(
        &format!("media.{}", present[0]),
        format!("{provider}/{route} does not support {}", present.join(", ")),
        Some(provider),
        Some(route),
    ))
}
