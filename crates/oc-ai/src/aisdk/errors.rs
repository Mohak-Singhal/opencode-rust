//! Classification of thrown and streamed AI SDK errors (`llmError`) from the bridge's error shape.

use super::BridgeError;
use crate::error::{
    AIError, ErrorKind, HttpContext, ProviderFailure, TransportOperation, TransportType,
    classify_provider_failure, rate_limit_details, retry_after_ms,
};
use indexmap::IndexMap;
use serde_json::Value;

pub(super) fn bridge_error(error: BridgeError, fallback: TransportOperation) -> AIError {
    match error {
        BridgeError::Provider { operation, shape } => error_from_shape(&shape, operation),
        BridgeError::Host(message) => AIError::transport(fallback, message, None, None),
    }
}

fn headers_of(value: Option<&Value>) -> IndexMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.to_lowercase(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// `RequestExecutor.httpFailure`.
fn http_failure(
    message: String,
    url: Option<&str>,
    status: Option<u16>,
    data: Option<Value>,
    headers: IndexMap<String, String>,
    body: Option<String>,
    cause: Option<String>,
) -> AIError {
    let retry_after = retry_after_ms(&headers);
    let rate_limit = rate_limit_details(&headers, retry_after);
    let http = match (status, url) {
        (Some(status), Some(url)) => Some(HttpContext {
            url: url.to_string(),
            status,
            headers,
        }),
        _ => None,
    };
    classify_provider_failure(ProviderFailure {
        message,
        status,
        raw_body: body,
        data,
        http,
        cause,
        retry_after_ms: retry_after,
        rate_limit,
    })
}

/// `llmError(error, operation)` from the bridge's error shape:
///
/// - `{kind: "api", message, url?, statusCode?, data?, responseHeaders?, responseBody?, isRetryable, code?, cause?}`:
///   an `APICallError` (message already resolved by `providerErrorMessage`; `code`: its cause's network code);
/// - `{kind: "network", message, code?, cause?}`: a runtime network failure;
/// - `{kind: "unknown", message, data?, responseBody?, cause?}`: anything else (`unknownErrorMessage`).
pub fn error_from_shape(shape: &Value, operation: TransportOperation) -> AIError {
    let kind = shape
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let message = shape
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Provider request failed")
        .to_string();
    let cause = shape.get("cause").and_then(Value::as_str).map(String::from);
    let data = shape.get("data").cloned().filter(|d| !d.is_null());
    let body = shape
        .get("responseBody")
        .and_then(Value::as_str)
        .map(String::from);
    match kind {
        "api" => {
            let url = shape.get("url").and_then(Value::as_str);
            let status = shape
                .get("statusCode")
                .and_then(Value::as_u64)
                .map(|s| s as u16);
            let failure = http_failure(
                message,
                url,
                status,
                data,
                headers_of(shape.get("responseHeaders")),
                body,
                cause.clone(),
            );
            let retryable = shape
                .get("isRetryable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if status.is_some() || !retryable {
                return failure;
            }
            let mut error = AIError::new(
                ErrorKind::Transport {
                    transport: TransportType::Http,
                    operation: TransportOperation::Request,
                    code: shape.get("code").and_then(Value::as_str).map(String::from),
                    url: url.map(String::from),
                    phase: None,
                    delivery: None,
                    recovery: None,
                    timeout: None,
                },
                failure.message.clone(),
            );
            error.body = failure.body.clone();
            error.http = failure.http.clone();
            error.cause = failure.cause.clone();
            error
        }
        "network" => {
            let code = shape.get("code").and_then(Value::as_str);
            let mut error = AIError::transport(operation, message, code, None);
            error.cause = cause;
            error
        }
        _ => http_failure(message, None, None, data, IndexMap::new(), body, cause),
    }
}
