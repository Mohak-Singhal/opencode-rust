//! Open Responses WebSocket channel (`protocols/open-responses-channel.ts`) and its continuation
//! driver (`protocols/open-responses-continuation.ts`).
//!
//! Routes that carry [`ChannelOptions`] (OpenAI, Azure and xAI Responses) send the request as one
//! `response.create` text frame when the caller supplies a [`ChannelExecutor`]; everything else, and
//! every call without an executor, stays on HTTP SSE. The continuation driver turns the next request
//! of a session into an incremental `previous_response_id` frame when the socket's last completed
//! exchange is a prefix of it.

use crate::error::AIError;
use crate::json::{Object, encode};
use crate::route::Headers;
use crate::route::websocket;
use serde_json::Value;
use std::fmt;
use std::sync::Arc;

mod base;
mod continuation;
mod event;

pub use base::BaseDriver;
pub use continuation::{ContinuationDriver, canonical, xai_continuation};
pub use event::{create_request, decode_channel_event, error_code};

#[cfg(test)]
use crate::error::ErrorKind;
#[cfg(test)]
use crate::route::websocket::{
    ChannelCheckpoint, ChannelCreate, ChannelDriver, ChannelMode, ChannelObservation,
};
#[cfg(test)]
use continuation::{CheckpointValue, incremental, invariant, rejected};

/// Fields to send next to `previous_response_id` on an incremental step, or `None` to send the step in
/// full (`OpenResponsesContinuation.Shape`).
pub type ShapeFn = Arc<dyn Fn(&Object) -> Option<Object> + Send + Sync>;

/// Whether an endpoint offers the WebSocket.
pub type ChannelEnabledFn = dyn Fn(&str) -> bool + Send + Sync;
/// HTTP URL → URL the socket connects to (before `https:` → `wss:`).
pub type ChannelUrlFn = dyn Fn(&str) -> String + Send + Sync;
/// Handshake headers from the request headers.
pub type ChannelHeadersFn = dyn Fn(Headers) -> Headers + Send + Sync;

/// `OpenResponsesChannel.Options`.
#[derive(Clone)]
pub struct ChannelOptions {
    pub id: String,
    pub name: String,
    pub rotate_after_ms: Option<u64>,
    /// Whether the endpoint (HTTP URL) offers the WebSocket; default yes.
    pub enabled: Option<Arc<ChannelEnabledFn>>,
    /// HTTP URL → URL the socket connects to (before `https:` → `wss:`).
    pub url: Option<Arc<ChannelUrlFn>>,
    /// Handshake headers from the request headers.
    pub headers: Option<Arc<ChannelHeadersFn>>,
    pub continuation: Option<ShapeFn>,
}

impl fmt::Debug for ChannelOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelOptions")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("rotate_after_ms", &self.rotate_after_ms)
            .finish()
    }
}

impl ChannelOptions {
    pub fn new(id: &str, name: &str, rotate_after_ms: Option<u64>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            rotate_after_ms,
            enabled: None,
            url: None,
            headers: None,
            continuation: None,
        }
    }

    pub fn enabled(mut self, f: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        self.enabled = Some(Arc::new(f));
        self
    }

    pub fn url(mut self, f: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
        self.url = Some(Arc::new(f));
        self
    }

    pub fn headers(mut self, f: impl Fn(Headers) -> Headers + Send + Sync + 'static) -> Self {
        self.headers = Some(Arc::new(f));
        self
    }

    pub fn continuation(
        mut self,
        f: impl Fn(&Object) -> Option<Object> + Send + Sync + 'static,
    ) -> Self {
        self.continuation = Some(Arc::new(f));
        self
    }

    /// Whether `url` (the HTTP endpoint) offers the WebSocket.
    pub fn offers(&self, url: &str) -> bool {
        self.enabled.as_ref().is_none_or(|f| f(url))
    }

    /// `transport.prepare` for the channel: the `response.create` request, socket URL and handshake
    /// headers. `json_body` is the HTTP body after the `http.body` overlay; `headers` the request
    /// headers after auth (no `content-type`).
    pub fn prepare(
        &self,
        url: &str,
        json_body: &Value,
        headers: &Headers,
    ) -> Result<PreparedChannel, AIError> {
        let request = create_request(json_body)?;
        let message = encode(&Value::Object(request.clone()));
        let mut headers = match &self.headers {
            Some(f) => f(headers.clone()),
            None => headers.clone(),
        };
        headers.shift_remove("content-length");
        let target = self
            .url
            .as_ref()
            .map(|f| f(url))
            .unwrap_or_else(|| url.to_string());
        Ok(PreparedChannel {
            url: websocket::to_websocket_url(&target)?,
            headers,
            rotate_after_ms: self.rotate_after_ms,
            request,
            message,
        })
    }

    /// The exchange driver: the base protocol checks wrapped by the continuation.
    pub fn driver(&self, prepared: &PreparedChannel) -> ContinuationDriver {
        ContinuationDriver::new(
            &self.id,
            &self.name,
            &prepared.request,
            BaseDriver::new(&self.id, &self.name, &prepared.message),
            self.continuation.clone(),
        )
    }
}

/// The channel half of a prepared request.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedChannel {
    pub url: String,
    pub headers: Headers,
    pub rotate_after_ms: Option<u64>,
    /// The decoded `response.create` request.
    pub request: Object,
    /// Its encoding.
    pub message: String,
}

#[cfg(test)]
#[path = "open_responses_channel_budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Object {
        v.as_object().unwrap().clone()
    }

    fn driver(request: Value, shape: Option<ShapeFn>) -> ContinuationDriver {
        let request = obj(request);
        let message = encode(&Value::Object(request.clone()));
        ContinuationDriver::new(
            "openai-responses",
            "OpenAI Responses",
            &request,
            BaseDriver::new("openai-responses", "OpenAI Responses", &message),
            shape,
        )
    }

    fn complete(
        d: &mut ContinuationDriver,
        create: &ChannelCreate,
        id: &str,
        output: Value,
    ) -> Option<ChannelCheckpoint> {
        d.observe(
            create,
            &json!({"type": "response.created", "response": {"id": id}}).to_string(),
        )
        .unwrap();
        for item in output.as_array().unwrap() {
            d.observe(
                create,
                &json!({"type": "response.output_item.done", "item": item}).to_string(),
            )
            .unwrap();
        }
        match d
            .observe(
                create,
                &json!({"type": "response.completed", "response": {"id": id, "output": output}})
                    .to_string(),
            )
            .unwrap()
        {
            ChannelObservation::Completed { checkpoint, .. } => checkpoint,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn create_request_tags_first_and_drops_http_fields() {
        let r = create_request(&json!({"model": "m", "stream": true, "input": [], "stream_options": {}, "background": false, "store": false})).unwrap();
        assert_eq!(
            encode(&Value::Object(r)),
            r#"{"type":"response.create","model":"m","input":[],"store":false}"#
        );
        assert_eq!(
            create_request(&json!([1])).unwrap_err().message,
            "Open Responses WebSocket body must be a JSON object"
        );
    }

    #[test]
    fn continues_a_custom_tool_call_from_completed_response_output() {
        let user = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Run it."}]});
        let first_request = json!({"type": "response.create", "model": "gpt-6-astra", "store": false, "input": [user]});
        let mut first = driver(first_request.clone(), None);
        let create = first.create(None).unwrap();
        let completed = json!({"type": "response.completed", "response": {"id": "resp_1", "output": [
            {"type": "custom_tool_call", "id": "ctc_1", "status": "completed", "call_id": "call_1", "name": "run", "input": "ls"}
        ]}});
        first
            .observe(
                &create,
                &json!({"type": "response.created", "response": {"id": "resp_1"}}).to_string(),
            )
            .unwrap();
        let checkpoint = match first.observe(&create, &completed.to_string()).unwrap() {
            ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
            other => panic!("{other:?}"),
        };
        let output =
            json!({"type": "custom_tool_call_output", "call_id": "call_1", "output": "a.txt"});
        let mut second = driver(
            json!({"type": "response.create", "model": "gpt-6-astra", "store": false, "input": [
                user, {"type": "custom_tool_call", "call_id": "call_1", "name": "run", "input": "ls"}, output
            ]}),
            None,
        );
        let create = second.create(Some(&checkpoint)).unwrap();
        assert_eq!(create.mode, ChannelMode::Incremental);
        let message: Value = serde_json::from_str(&create.message).unwrap();
        assert_eq!(message["previous_response_id"], "resp_1");
        assert_eq!(message["input"], json!([output]));
    }

    #[test]
    fn continuation_sends_the_appended_input_incrementally() {
        let user = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]});
        let call = json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "read", "arguments": "{\"path\":\"a\"}", "status": "completed"});
        let mut first = driver(
            json!({"type": "response.create", "model": "m", "input": [user], "store": false}),
            None,
        );
        let create = first.create(None).unwrap();
        assert_eq!(create.mode, ChannelMode::Full);
        let checkpoint = complete(&mut first, &create, "resp_1", json!([call])).unwrap();
        assert_eq!(checkpoint.protocol, "open-responses.websocket.v1");

        // The replayed call has re-serialized arguments and no status: still the same item.
        let replay = json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "read", "arguments": "{\"path\": \"a\"}"});
        let output = json!({"type": "function_call_output", "call_id": "c1", "output": "x"});
        let mut second = driver(
            json!({"type": "response.create", "model": "m", "input": [user, replay, output], "store": false, "previous_response_id": "ignored"}),
            None,
        );
        let create = second.create(Some(&checkpoint)).unwrap();
        assert_eq!(create.mode, ChannelMode::Incremental);
        assert_eq!(
            create.message,
            encode(
                &json!({"type": "response.create", "model": "m", "input": [output], "store": false, "previous_response_id": "resp_1"})
            )
        );

        // A changed invariant (model) or a rewritten history goes full.
        let mut other = driver(
            json!({"type": "response.create", "model": "n", "input": [user, replay, output], "store": false}),
            None,
        );
        assert_eq!(
            other.create(Some(&checkpoint)).unwrap().mode,
            ChannelMode::Full
        );
        let mut rewritten = driver(
            json!({"type": "response.create", "model": "m", "input": [output, output, output], "store": false}),
            None,
        );
        assert_eq!(
            rewritten.create(Some(&checkpoint)).unwrap().mode,
            ChannelMode::Full
        );
        // No new items: full.
        let mut same = driver(
            json!({"type": "response.create", "model": "m", "input": [user, replay], "store": false}),
            None,
        );
        assert_eq!(
            same.create(Some(&checkpoint)).unwrap().mode,
            ChannelMode::Full
        );
    }

    #[test]
    fn xai_shape_declines_unstored_and_drops_instructions() {
        let user = json!({"type": "message", "role": "user", "content": "a"});
        let shape: ShapeFn = Arc::new(xai_continuation);
        let mut first = driver(
            json!({"type": "response.create", "model": "m", "instructions": "x", "input": [user], "store": true}),
            Some(shape.clone()),
        );
        let create = first.create(None).unwrap();
        let checkpoint = complete(&mut first, &create, "resp_1", json!([{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "b", "annotations": []}]}])).unwrap();
        let next = json!({"type": "message", "role": "user", "content": "c"});
        let mut second = driver(
            json!({"type": "response.create", "model": "m", "instructions": "x", "input": [user, {"role": "assistant", "content": [{"type": "output_text", "text": "b"}]}, next], "store": true}),
            Some(shape.clone()),
        );
        let create = second.create(Some(&checkpoint)).unwrap();
        assert_eq!(create.mode, ChannelMode::Incremental);
        assert_eq!(
            create.message,
            encode(
                &json!({"type": "response.create", "model": "m", "input": [next], "store": true, "previous_response_id": "resp_1"})
            )
        );
        let mut unstored = driver(
            json!({"type": "response.create", "model": "m", "input": [user, next], "store": false}),
            Some(shape),
        );
        assert_eq!(
            unstored.create(Some(&checkpoint)).unwrap().mode,
            ChannelMode::Full
        );
    }

    #[test]
    fn rejections_and_protocol_errors() {
        let mut d = driver(
            json!({"type": "response.create", "model": "m", "input": []}),
            None,
        );
        let create = d.create(None).unwrap();
        let frame = json!({"type": "error", "status": 400, "error": {"code": "previous_response_not_found", "message": "gone"}}).to_string();
        match d.observe(&create, &frame).unwrap() {
            ChannelObservation::Rejected { error, recovery } => {
                assert_eq!(recovery, "retry-full");
                assert_eq!(error.message, "previous_response_not_found: gone");
                assert_eq!(error.body.as_deref(), Some(frame.as_str()));
                assert!(
                    matches!(&*error.kind, ErrorKind::Transport { delivery: Some(d), recovery: Some(r), .. } if d == "rejected" && r == "retry-full")
                );
            }
            other => panic!("{other:?}"),
        }
        let mut d = driver(
            json!({"type": "response.create", "model": "m", "input": []}),
            None,
        );
        let create = d.create(None).unwrap();
        let err = d
            .observe(
                &create,
                r#"{"type":"response.output_text.delta","delta":"x"}"#,
            )
            .unwrap_err();
        assert_eq!(
            err.message,
            "OpenAI Responses emitted response.output_text.delta before response.created"
        );
        let err = d.observe(&create, "not json").unwrap_err();
        assert_eq!(err.message, "Invalid OpenAI Responses WebSocket event");
        // A bare error envelope classifies.
        let mut d = driver(
            json!({"type": "response.create", "model": "m", "input": []}),
            None,
        );
        let create = d.create(None).unwrap();
        match d
            .observe(
                &create,
                r#"{"error":{"message":"busy","type":"server_error"}}"#,
            )
            .unwrap()
        {
            ChannelObservation::ProviderFailure(e) => assert_eq!(e.message, "busy"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn canonical_sorts_keys_and_numbers() {
        assert_eq!(
            canonical(&json!({"b": 1.0, "a": [true, null, "x"]})),
            r#"{"a":[true,null,"x"],"b":1}"#
        );
    }
}
