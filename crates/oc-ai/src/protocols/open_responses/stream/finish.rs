//! [`ResponsesParser`] finish-reason mapping and response completion, failure and incompletion.

use super::{ResponsesParser, content_filter_category, map_usage_in};
use crate::error::AIError;
use crate::json::Object;
use crate::protocols::tool_stream::StreamKey;
use crate::types::{FinishReason, FinishReasonDetails, LLMEvent};
use serde_json::Value;

impl ResponsesParser {
    fn map_finish(&self, event: &Value) -> FinishReason {
        let reason = event
            .get("response")
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        match reason {
            None => {
                if self.has_function_call {
                    FinishReason::ToolCalls
                } else if event.get("type").and_then(Value::as_str) == Some("response.incomplete") {
                    FinishReason::Unknown
                } else {
                    FinishReason::Stop
                }
            }
            Some("max_output_tokens") => FinishReason::Length,
            Some("content_filter") => FinishReason::ContentFilter,
            Some(_) => {
                if self.has_function_call {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Unknown
                }
            }
        }
    }

    pub(super) fn on_response_finish(
        &mut self,
        event: &Value,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        if event.get("type").and_then(Value::as_str) == Some("response.completed") {
            let output = event
                .get("response")
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (index, raw) in output.iter().enumerate() {
                let item = self.resolve_item(raw, Some(index as i64));
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "compaction"
                    && self.lifecycle.step_started
                    && !self.completed_compactions.contains(&id)
                {
                    return Err(self.err(
                        "Cannot recover a compaction checkpoint after output has been emitted",
                    ));
                }
                let recoverable = kind == "compaction"
                    || ((kind == "function_call" || kind == "custom_tool_call")
                        && self.tools.contains(&StreamKey::Id(id)));
                if recoverable {
                    self.on_output_item_done(&item, events)?;
                }
            }
            let mut pending = vec![];
            self.tools.finish_all(&mut pending)?;
            if pending.iter().any(|e| {
                matches!(
                    e,
                    LLMEvent::ToolCall { .. } | LLMEvent::ToolInputError { .. }
                )
            }) {
                self.has_function_call = true;
            }
            events.extend(pending);
        }
        let response = event.get("response");
        let raw = response
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str)
            .map(String::from);
        // Copilot reports its billing on the terminal event, beside `response`.
        let usage = map_usage_in(
            response.and_then(|r| r.get("usage")),
            &self.key,
            &[event, response.unwrap_or(&Value::Null)],
        );
        let rid = response
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let tier = response
            .and_then(|r| r.get("service_tier"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let metadata = if rid.is_some() || tier.is_some() {
            let mut o = Object::new();
            if let Some(r) = response.and_then(|r| r.get("id")) {
                o.insert("responseId".into(), r.clone());
            }
            if let Some(t) = response.and_then(|r| r.get("service_tier")) {
                o.insert("serviceTier".into(), t.clone());
            }
            Some(self.pm(Value::Object(o)))
        } else {
            None
        };
        let mut reason = FinishReasonDetails::raw(self.map_finish(event), raw);
        if reason.normalized == FinishReason::ContentFilter {
            reason.category =
                content_filter_category(response.and_then(|r| r.get("content_filters")));
        }
        self.lifecycle.finish(events, reason, usage, metadata);
        Ok(())
    }
}
