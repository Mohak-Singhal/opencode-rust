//! Byte-stream helpers: the response body stream, HTTP framing and Gemini checkpoint observation.

use super::Compiled;
use crate::error::{AIError, HttpContext, TransportOperation};
use crate::route::framing::{Frame, Framer};
use crate::route::transport;
use crate::route::transport::{HttpHook, Timeouts};
use crate::route::websocket::FrameStream;
use futures::StreamExt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// `GeminiCheckpoint`: the first candidate's `continuationToken` and `finishReason` of one frame. A
/// finish without a token clears the token; a frame that does not decode leaves both unchanged.
pub(super) fn observe_checkpoint(
    frame: &Frame,
    token: &mut Option<String>,
    finish_reason: &mut Option<String>,
) {
    use serde_json::Value;
    let parsed;
    let event = match frame {
        Frame::Json(value) => value,
        Frame::Text(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => {
                parsed = value;
                &parsed
            }
            Err(_) => return,
        },
    };
    let nullable_string = |v: Option<&Value>| match v {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => None,
    };
    let candidates = match event.get("candidates") {
        Some(Value::Array(candidates)) => candidates,
        _ => return,
    };
    // Every candidate must decode for the checkpoint to decode.
    let mut decoded = vec![];
    for candidate in candidates {
        let Some(o) = candidate.as_object() else {
            return;
        };
        let (Some(reason), Some(continuation)) = (
            nullable_string(o.get("finishReason")),
            nullable_string(o.get("continuationToken")),
        ) else {
            return;
        };
        decoded.push((reason, continuation));
    }
    let Some((reason, continuation)) = decoded.into_iter().next() else {
        return;
    };
    // `terminalFinishReason`: `FINISH_REASON_UNSPECIFIED` does not end the request.
    let reason = reason.filter(|r| !r.is_empty() && r != "FINISH_REASON_UNSPECIFIED");
    *token = match continuation {
        Some(t) => Some(t),
        None if reason.is_some() => None,
        None => token.take(),
    };
    if let Some(reason) = reason {
        *finish_reason = Some(reason);
    }
}

/// The response body with the chunk timeout, the whole-request deadline and cancellation applied.
pub(super) fn body_stream(
    execution: transport::HttpExecution,
    timeouts: Timeouts,
    started: tokio::time::Instant,
    cancel: CancellationToken,
) -> futures::stream::BoxStream<'static, Result<bytes::Bytes, AIError>> {
    let http = execution.http;
    let mut body = execution.body;
    let deadline = timeouts.total.map(|t| started + t);
    Box::pin(async_stream::stream! {
        loop {
            let chunk_timeout = timeouts.chunk;
            let next = async {
                match chunk_timeout {
                    Some(limit) => match tokio::time::timeout(limit, body.next()).await {
                        Ok(v) => Ok(v),
                        Err(_) => Err(AIError::transport(TransportOperation::Read, "Timed out waiting for response data", Some("Timeout"), Some(&http.url)).with_http(Some(http.clone())).with_timeout_scope(crate::error::TimeoutScope::Chunk)),
                    },
                    None => Ok(body.next().await),
                }
            };
            let total = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => futures::future::pending::<()>().await,
                }
            };
            let item = tokio::select! {
                _ = cancel.cancelled() => {
                    yield Err(AIError::transport(TransportOperation::Read, "Request aborted", Some("Aborted"), Some(&http.url)).with_http(Some(http.clone())));
                    return;
                }
                _ = total => {
                    yield Err(AIError::transport(TransportOperation::Read, "Timed out waiting for the response to complete", Some("Timeout"), Some(&http.url)).with_http(Some(http.clone())).with_timeout_scope(crate::error::TimeoutScope::Total));
                    return;
                }
                item = next => item,
            };
            match item {
                Err(e) => { yield Err(e); return; }
                Ok(None) => return,
                Ok(Some(Err(e))) => { yield Err(e); return; }
                Ok(Some(Ok(bytes))) => yield Ok(bytes),
            }
        }
    })
}

/// The HTTP fallback of a channel exchange: the prepared request over HTTP, framed into the text frames
/// the route parses (`http.execute(prepared.http, ...)` → `execution.frames`).
pub(super) fn http_frames(
    client: reqwest::Client,
    compiled: Compiled,
    hook: Option<Arc<dyn HttpHook>>,
    cancel: CancellationToken,
    slot: Arc<parking_lot::Mutex<Option<HttpContext>>>,
) -> FrameStream {
    Box::pin(async_stream::stream! {
        let timeouts = Timeouts::from_request(&compiled.request);
        let started = tokio::time::Instant::now();
        let url = compiled.prepared.url.clone();
        let execution = tokio::select! {
            _ = cancel.cancelled() => {
                yield Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&url)));
                return;
            }
            result = transport::execute_with(&client, &compiled.prepared, timeouts, hook.as_deref()) => result,
        };
        let execution = match execution {
            Ok(e) => e,
            Err(e) => { yield Err(e); return; }
        };
        *slot.lock() = Some(execution.http.clone());
        let http = execution.http.clone();
        let mut framer = Framer::new(&compiled.request.model.route.framing);
        let mut body = body_stream(execution, timeouts, started, cancel);
        while let Some(item) = body.next().await {
            match item.and_then(|bytes| framer.push(&bytes).map_err(|e| e.with_http(Some(http.clone())))) {
                Ok(frames) => for f in frames { yield Ok(f.raw()); },
                Err(e) => { yield Err(e); return; }
            }
        }
        match framer.finish() {
            Ok(frames) => for f in frames { yield Ok(f.raw()); },
            Err(e) => yield Err(e.with_http(Some(http))),
        }
    })
}
