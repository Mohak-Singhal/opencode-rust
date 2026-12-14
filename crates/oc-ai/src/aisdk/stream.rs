//! Raising `LanguageModelV3StreamPart`s to [`LLMEvent`]s (`streamLanguage`, `streamPartEvents`).

use super::errors::{bridge_error, error_from_shape};
use super::{AiSdkBridge, ROUTE, StreamCall};
use crate::client::LLMStream;
use crate::error::{AIError, TransportOperation};
use crate::json::encode;
use crate::protocols::shared::parse_tool_input;
use crate::route::PreparedStream;
use crate::route::transport::HttpHook;
use crate::types::{
    FinishReason, FinishReasonDetails, LLMEvent, LLMRequest, ProviderMetadata, ToolContent,
    ToolResultValue, Usage,
};
use futures::StreamExt;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) struct AiSdkStream {
    pub(super) bridge: Arc<dyn AiSdkBridge>,
    pub(super) info: Value,
}

impl PreparedStream for AiSdkStream {
    fn stream(
        &self,
        _request: LLMRequest,
        body: Value,
        hook: Option<Arc<dyn HttpHook>>,
        cancel: CancellationToken,
    ) -> LLMStream {
        let bridge = self.bridge.clone();
        let info = self.info.clone();
        let stream = async_stream::stream! {
            let mut state = StreamState::default();
            yield Ok(LLMEvent::StepStart { index: state.step });
            let call = StreamCall { model: info, options: body, hook, cancel: cancel.clone() };
            let started = tokio::select! {
                _ = cancel.cancelled() => {
                    yield Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), None));
                    return;
                }
                result = bridge.stream(call) => result,
            };
            let mut parts = match started {
                Ok(parts) => parts,
                Err(error) => {
                    yield Err(bridge_error(error, TransportOperation::Request));
                    return;
                }
            };
            loop {
                let next = tokio::select! {
                    _ = cancel.cancelled() => {
                        yield Err(AIError::transport(TransportOperation::Read, "Request aborted", Some("Aborted"), None));
                        return;
                    }
                    next = parts.next() => next,
                };
                match next {
                    None => break,
                    Some(Err(error)) => {
                        yield Err(bridge_error(error, TransportOperation::Read));
                        return;
                    }
                    Some(Ok(part)) => match state.events(&part) {
                        Ok(events) => {
                            for event in events {
                                yield Ok(event);
                            }
                        }
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    },
                }
            }
        };
        Box::pin(stream)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[derive(Default)]
pub(super) struct StreamState {
    step: u32,
    tool_names: HashMap<String, String>,
    text: Option<String>,
    reasoning: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Fragment {
    Text,
    Reasoning,
}

fn str_field(part: &Value, key: &str) -> String {
    match part.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => encode(other),
    }
}

/// `providerMetadata(value)`: kept only when it is a `ProviderMetadata` record of records.
fn provider_metadata(value: Option<&Value>) -> Option<ProviderMetadata> {
    let object = value?.as_object()?;
    if object.values().all(Value::is_object) {
        Some(object.clone())
    } else {
        None
    }
}

fn number(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0) as u64)
}

/// `usage(input)`.
fn usage(input: Option<&Value>) -> Option<Usage> {
    let input = input?;
    let tokens = |side: &str, key: &str| number(input.get(side).and_then(|s| s.get(key)));
    let input_total = tokens("inputTokens", "total");
    let output_total = tokens("outputTokens", "total");
    let out = Usage {
        context_tokens: None,
        input_tokens: input_total,
        non_cached_input_tokens: tokens("inputTokens", "noCache"),
        cache_read_input_tokens: tokens("inputTokens", "cacheRead"),
        cache_write_input_tokens: tokens("inputTokens", "cacheWrite"),
        output_tokens: output_total,
        reasoning_tokens: tokens("outputTokens", "reasoning"),
        total_tokens: match (input_total, output_total) {
            (Some(i), Some(o)) => Some(i + o),
            _ => None,
        },
        cost: None,
        provider_metadata: None,
    };
    if out == Usage::default() {
        None
    } else {
        Some(out)
    }
}

/// `finishReason(value)`: `other` → `unknown`.
fn finish_reason(value: Option<&Value>) -> FinishReasonDetails {
    let unified = value
        .and_then(|v| v.get("unified"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let normalized = if unified == "other" {
        FinishReason::Unknown
    } else {
        serde_json::from_value::<FinishReason>(Value::String(unified.into()))
            .unwrap_or(FinishReason::Unknown)
    };
    FinishReasonDetails {
        normalized,
        raw: value
            .and_then(|v| v.get("raw"))
            .and_then(Value::as_str)
            .map(String::from),
        category: None,
        explanation: None,
    }
}

fn fragment_end(
    kind: Fragment,
    id: String,
    provider_metadata: Option<ProviderMetadata>,
) -> LLMEvent {
    match kind {
        Fragment::Text => LLMEvent::TextEnd {
            id,
            text: None,
            provider_metadata,
        },
        Fragment::Reasoning => LLMEvent::ReasoningEnd {
            id,
            text: None,
            provider_metadata,
        },
    }
}

impl StreamState {
    fn slot(&mut self, kind: Fragment) -> &mut Option<String> {
        match kind {
            Fragment::Text => &mut self.text,
            Fragment::Reasoning => &mut self.reasoning,
        }
    }

    /// A start or delta for another fragment closes the open one; repeated starts are ignored.
    fn open(
        &mut self,
        kind: Fragment,
        id: &str,
        provider_metadata: Option<ProviderMetadata>,
    ) -> Vec<LLMEvent> {
        let slot = self.slot(kind);
        if slot.as_deref() == Some(id) {
            return vec![];
        }
        let previous = slot.replace(id.to_string());
        let start = match kind {
            Fragment::Text => LLMEvent::TextStart {
                id: id.to_string(),
                provider_metadata,
            },
            Fragment::Reasoning => LLMEvent::ReasoningStart {
                id: id.to_string(),
                provider_metadata,
            },
        };
        match previous {
            None => vec![start],
            Some(open) => vec![fragment_end(kind, open, None), start],
        }
    }

    /// Ends for fragments that are not open are dropped.
    fn close(
        &mut self,
        kind: Fragment,
        id: &str,
        provider_metadata: Option<ProviderMetadata>,
    ) -> Vec<LLMEvent> {
        let slot = self.slot(kind);
        if slot.as_deref() != Some(id) {
            return vec![];
        }
        *slot = None;
        vec![fragment_end(kind, id.to_string(), provider_metadata)]
    }

    /// `streamPartEvents(state, part)`.
    pub(super) fn events(&mut self, part: &Value) -> Result<Vec<LLMEvent>, AIError> {
        let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = str_field(part, "id");
        let metadata = provider_metadata(part.get("providerMetadata"));
        Ok(match kind {
            "text-start" => self.open(Fragment::Text, &id, metadata),
            "text-delta" => {
                let mut out = self.open(Fragment::Text, &id, None);
                out.push(LLMEvent::TextDelta {
                    id,
                    text: str_field(part, "delta"),
                    provider_metadata: metadata,
                });
                out
            }
            "text-end" => self.close(Fragment::Text, &id, metadata),
            "reasoning-start" => self.open(Fragment::Reasoning, &id, metadata),
            "reasoning-delta" => {
                let mut out = self.open(Fragment::Reasoning, &id, None);
                out.push(LLMEvent::ReasoningDelta {
                    id,
                    text: str_field(part, "delta"),
                    provider_metadata: metadata,
                });
                out
            }
            "reasoning-end" => self.close(Fragment::Reasoning, &id, metadata),
            "tool-input-start" => {
                let name = str_field(part, "toolName");
                self.tool_names.insert(id.clone(), name.clone());
                vec![LLMEvent::ToolInputStart {
                    id,
                    name,
                    namespace: None,
                    provider_executed: part.get("providerExecuted").and_then(Value::as_bool),
                    provider_metadata: metadata,
                }]
            }
            "tool-input-delta" => {
                let name = self
                    .tool_names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "unknown".into());
                vec![LLMEvent::ToolInputDelta {
                    id,
                    name,
                    namespace: None,
                    text: str_field(part, "delta"),
                    input: None,
                }]
            }
            "tool-input-end" => {
                let name = self
                    .tool_names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "unknown".into());
                vec![LLMEvent::ToolInputEnd {
                    id,
                    name,
                    namespace: None,
                    provider_metadata: metadata,
                }]
            }
            "tool-call" => {
                let call_id = str_field(part, "toolCallId");
                let name = str_field(part, "toolName");
                self.tool_names.insert(call_id.clone(), name.clone());
                let raw = str_field(part, "input");
                let executed = part.get("providerExecuted").and_then(Value::as_bool);
                match parse_tool_input(ROUTE, &name, &raw) {
                    Ok(input) => vec![LLMEvent::ToolCall {
                        id: call_id,
                        name,
                        namespace: None,
                        input,
                        provider_executed: executed,
                        provider_metadata: metadata,
                    }],
                    Err(error) if executed == Some(true) => return Err(error),
                    Err(_) => vec![LLMEvent::ToolInputError {
                        id: call_id,
                        name,
                        namespace: None,
                        raw,
                    }],
                }
            }
            "tool-result" => {
                let call_id = str_field(part, "toolCallId");
                self.tool_names.remove(&call_id);
                let value = part.get("result").cloned().unwrap_or(Value::Null);
                let result = serde_json::from_value::<ToolResultValue>(value.clone())
                    .ok()
                    .filter(|_| is_tool_result_value(&value))
                    .unwrap_or_else(|| {
                        if part.get("isError").and_then(Value::as_bool) == Some(true) {
                            ToolResultValue::Error(value)
                        } else {
                            ToolResultValue::Json(value)
                        }
                    });
                vec![LLMEvent::ToolResult {
                    id: call_id,
                    name: str_field(part, "toolName"),
                    namespace: None,
                    result,
                    output: None,
                    provider_executed: Some(true),
                    provider_metadata: metadata,
                }]
            }
            "finish" => {
                let index = self.step;
                self.step += 1;
                let reason = finish_reason(part.get("finishReason"));
                let usage = usage(part.get("usage"));
                vec![
                    LLMEvent::StepFinish {
                        index,
                        reason: reason.clone(),
                        usage: usage.clone(),
                        provider_metadata: metadata.clone(),
                    },
                    LLMEvent::Finish {
                        reason,
                        usage,
                        provider_metadata: metadata,
                    },
                ]
            }
            "error" => {
                return Err(error_from_shape(
                    part.get("error").unwrap_or(&Value::Null),
                    TransportOperation::Read,
                ));
            }
            // stream-start, response-metadata, raw, file, source, tool-approval-request
            _ => vec![],
        })
    }
}

/// `Schema.is(ToolResultValue)`: `{type, value}` with a known type and a value of that type.
fn is_tool_result_value(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    match (
        object.get("type").and_then(Value::as_str),
        object.get("value"),
    ) {
        (Some("json" | "text" | "error"), Some(_)) => true,
        (Some("content"), Some(Value::Array(_))) => {
            serde_json::from_value::<Vec<ToolContent>>(object["value"].clone()).is_ok()
        }
        _ => false,
    }
}
