//! Continuation driver that turns appended requests into incremental `previous_response_id` frames.

use super::ShapeFn;
use super::base::BaseDriver;
use super::event::{decode_channel_event, error_code, event_error, event_type, response_id};
use crate::error::{AIError, ErrorKind, TransportOperation};
use crate::json::{Object, encode, js_number_string};
use crate::route::websocket::{
    self, ChannelCheckpoint, ChannelCreate, ChannelDriver, ChannelMode, ChannelObservation,
};
use serde_json::Value;

const PROTOCOL: &str = "open-responses.websocket.v1";
const VERSION: i64 = 1;

/// Continuation state of a checkpoint (`CheckpointValue`).
pub(super) struct CheckpointValue {
    pub(super) response_id: String,
    pub(super) request: Object,
    pub(super) output: Vec<Value>,
}

fn checkpoint_value(checkpoint: Option<&ChannelCheckpoint>) -> Option<CheckpointValue> {
    let checkpoint = checkpoint?;
    if checkpoint.protocol != PROTOCOL {
        return None;
    }
    let value = checkpoint.value.as_object()?;
    if value.get("version").and_then(Value::as_i64) != Some(VERSION) {
        return None;
    }
    let response_id = value
        .get("responseID")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())?;
    let request = value.get("request").and_then(Value::as_object)?;
    let output = value.get("output").and_then(Value::as_array)?;
    Some(CheckpointValue {
        response_id: response_id.into(),
        request: request.clone(),
        output: output.clone(),
    })
}

/// `canonical`: JSON with sorted keys (undefined members are absent here).
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            // `Array.prototype.sort` compares UTF-16 code units.
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        encode(&Value::String((*k).clone())),
                        canonical(&o[k.as_str()])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Number(n) => js_number_string(n),
        other => encode(other),
    }
}

/// `json(value)`: a string holding JSON is compared parsed.
fn parsed(value: &Value) -> Value {
    match value {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| value.clone()),
        other => other.clone(),
    }
}

fn copy(out: &mut Object, from: &Object, key: &str) {
    if let Some(v) = from.get(key) {
        out.insert(key.into(), v.clone());
    }
}

/// `comparable`: the parts of an item that replay in model input.
fn comparable(value: &Value) -> Value {
    let Value::Object(o) = value else {
        return value.clone();
    };
    let kind = o.get("type").and_then(Value::as_str);
    if kind == Some("message") && o.get("role").and_then(Value::as_str) == Some("assistant") {
        let mut out = Object::new();
        out.insert("role".into(), Value::String("assistant".into()));
        if let Some(content) = o.get("content") {
            // Annotations and logprobs describe the response, not the text replayed in model input.
            let content = match content {
                Value::Array(parts) => Value::Array(
                    parts
                        .iter()
                        .map(|part| match part {
                            Value::Object(p)
                                if p.get("type").and_then(Value::as_str) == Some("output_text") =>
                            {
                                let mut q = Object::new();
                                copy(&mut q, p, "type");
                                copy(&mut q, p, "text");
                                Value::Object(q)
                            }
                            other => other.clone(),
                        })
                        .collect(),
                ),
                other => other.clone(),
            };
            out.insert("content".into(), content);
        }
        copy(&mut out, o, "phase");
        return Value::Object(out);
    }
    if kind == Some("function_call") {
        let mut out = Object::new();
        copy(&mut out, o, "type");
        copy(&mut out, o, "call_id");
        copy(&mut out, o, "name");
        if let Some(arguments) = o.get("arguments") {
            out.insert("arguments".into(), parsed(arguments));
        }
        return Value::Object(out);
    }
    if kind == Some("custom_tool_call") {
        let mut out = Object::new();
        copy(&mut out, o, "type");
        copy(&mut out, o, "call_id");
        copy(&mut out, o, "name");
        copy(&mut out, o, "input");
        return Value::Object(out);
    }
    if kind == Some("reasoning") {
        let mut out = Object::new();
        copy(&mut out, o, "type");
        copy(&mut out, o, "summary");
        copy(&mut out, o, "encrypted_content");
        return Value::Object(out);
    }
    value.clone()
}

/// `invariant`: everything except the type tag, the input and the continuation pointer.
///
/// `max_output_tokens` bounds this response, not the chain, so its value may change; its presence is chain state (a
/// delta that omits it inherits the checkpoint value, so removing it needs a full request). v2.4.6
/// `open-responses-continuation.ts:101-112` (#68610).
pub(super) fn invariant(request: &Object) -> Value {
    Value::Object(
        request
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "type" | "input" | "previous_response_id"))
            .map(|(k, v)| {
                if k == "max_output_tokens" {
                    (k.clone(), Value::Bool(true))
                } else {
                    (k.clone(), v.clone())
                }
            })
            .collect(),
    )
}

/// `incremental`: the input items after the checkpoint's request and output, when those are a prefix.
pub(super) fn incremental(request: &Object, checkpoint: &CheckpointValue) -> Option<Vec<Value>> {
    let input = request.get("input")?.as_array()?;
    let previous = checkpoint.request.get("input")?.as_array()?;
    if canonical(&invariant(request)) != canonical(&invariant(&checkpoint.request)) {
        return None;
    }
    let baseline: Vec<&Value> = previous.iter().chain(checkpoint.output.iter()).collect();
    if input.len() <= baseline.len() {
        return None;
    }
    if !baseline
        .iter()
        .enumerate()
        .all(|(i, item)| canonical(&comparable(item)) == canonical(&comparable(&input[i])))
    {
        return None;
    }
    Some(input[baseline.len()..].to_vec())
}

pub(super) fn rejected(error: AIError, recovery: &str) -> ChannelObservation {
    let mut out = websocket::transport_error(
        error.message.clone(),
        TransportOperation::Read,
        websocket::WsError {
            phase: Some("receive"),
            delivery: Some("rejected"),
            ..Default::default()
        },
    );
    if let ErrorKind::Transport { recovery: r, .. } = &mut *out.kind {
        *r = Some(recovery.into());
    }
    out.body = error.body;
    out.http = error.http;
    out.cause = error.cause;
    ChannelObservation::Rejected {
        error: out,
        recovery: recovery.into(),
    }
}

/// `OpenResponsesContinuation.driver`.
pub struct ContinuationDriver {
    id: String,
    name: String,
    request: Object,
    base: BaseDriver,
    shape: Option<ShapeFn>,
    output: Vec<Value>,
}

impl ContinuationDriver {
    pub fn new(
        id: &str,
        name: &str,
        request: &Object,
        base: BaseDriver,
        shape: Option<ShapeFn>,
    ) -> Self {
        let mut request = request.clone();
        request.shift_remove("previous_response_id");
        Self {
            id: id.into(),
            name: name.into(),
            request,
            base,
            shape,
            output: vec![],
        }
    }

    fn has_trigger(&self) -> bool {
        self.request
            .get("input")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item.get("type").and_then(Value::as_str) == Some("compaction_trigger")
                })
            })
    }
}

impl ChannelDriver for ContinuationDriver {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> Result<ChannelCreate, AIError> {
        self.output.clear();
        let full = || ChannelCreate {
            message: encode(&Value::Object(self.request.clone())),
            mode: ChannelMode::Full,
        };
        let Some(previous) = checkpoint_value(checkpoint) else {
            return Ok(full());
        };
        // Ask the route first: diffing the whole history is wasted when it declines the continuation.
        let fields = match &self.shape {
            Some(shape) => shape(&self.request),
            None => Some(self.request.clone()),
        };
        let Some(mut fields) = fields else {
            return Ok(full());
        };
        let Some(delta) = incremental(&self.request, &previous) else {
            return Ok(full());
        };
        fields.insert("input".into(), Value::Array(delta));
        fields.insert(
            "previous_response_id".into(),
            Value::String(previous.response_id),
        );
        Ok(ChannelCreate {
            message: encode(&Value::Object(fields)),
            mode: ChannelMode::Incremental,
        })
    }

    fn observe(
        &mut self,
        create: &ChannelCreate,
        frame: &str,
    ) -> Result<ChannelObservation, AIError> {
        let Some(event) = decode_channel_event(frame) else {
            return Err(event_error(
                &self.id,
                format!("Invalid {} WebSocket event", self.name),
                frame,
            ));
        };
        let observation = self.base.observe(create, frame)?;
        if event_type(&event) == "response.output_item.done"
            && let Some(item) = event.get("item").filter(|i| !i.is_null())
        {
            self.output.push(item.clone());
        }
        if let ChannelObservation::ProviderFailure(error) = &observation {
            match error_code(&event).as_deref() {
                Some("previous_response_not_found") => {
                    return Ok(rejected(error.clone(), "retry-full"));
                }
                Some("websocket_connection_limit_reached") => {
                    return Ok(rejected(error.clone(), "rotate-and-retry-full"));
                }
                _ => {}
            }
            // Only the continuation distinguishes an incremental send from a full one, so an unclassified
            // invalid request there is retried full; Codex reports a stale previous_response_id that way, with
            // no code. Classified failures such as context overflow keep their runner-owned recovery.
            if create.mode == ChannelMode::Incremental
                && matches!(
                    &*error.kind,
                    ErrorKind::InvalidRequest {
                        classification: None,
                        ..
                    }
                )
            {
                return Ok(rejected(error.clone(), "retry-full"));
            }
        }
        let ChannelObservation::Completed { frame, .. } = &observation else {
            return Ok(observation);
        };
        // A trigger installs a different context window. Clear the append baseline, retaining the socket.
        if self.has_trigger() {
            return Ok(observation);
        }
        let Some(id) = response_id(&event).filter(|s| !s.trim().is_empty()) else {
            return Ok(observation);
        };
        let completed = event
            .get("response")
            .and_then(|r| r.get("output"))
            .and_then(Value::as_array)
            .filter(|o| !o.is_empty());
        // Completion can re-encrypt reasoning. Callers replay the item already emitted by output_item.done.
        let output: Vec<Value> = match completed {
            Some(items) => items
                .iter()
                .map(|item| {
                    let reasoning = item.get("type").and_then(Value::as_str) == Some("reasoning");
                    match item.get("id") {
                        Some(item_id) if reasoning => self
                            .output
                            .iter()
                            .find(|done| {
                                done.get("type") == item.get("type")
                                    && done.get("id") == Some(item_id)
                            })
                            .cloned()
                            .unwrap_or_else(|| item.clone()),
                        _ => item.clone(),
                    }
                })
                .collect(),
            None => self.output.clone(),
        };
        let mut value = Object::new();
        value.insert("version".into(), Value::from(VERSION));
        value.insert("responseID".into(), Value::String(id.into()));
        value.insert("request".into(), Value::Object(self.request.clone()));
        value.insert("output".into(), Value::Array(output));
        Ok(ChannelObservation::Completed {
            frame: frame.clone(),
            checkpoint: Some(ChannelCheckpoint {
                protocol: PROTOCOL.into(),
                value: Value::Object(value),
            }),
        })
    }
}

/// xAI continues a chain only from stored responses: with `store: false` (the route default)
/// `previous_response_id` fails, so those steps are sent in full over the reused connection. It also
/// rejects `instructions` next to `previous_response_id` and keeps the instructions of the response it
/// continues.
pub fn xai_continuation(request: &Object) -> Option<Object> {
    let mut rest = request.clone();
    rest.shift_remove("instructions");
    if rest.get("store") == Some(&Value::Bool(false)) {
        return None;
    }
    Some(rest)
}
