//! Consuming the model's event stream (`publish`).

use std::sync::Arc;

use oc_ai::types::ProviderMetadata;
use oc_ai::{FinishReasonDetails, LLMEvent, ToolResultValue, Usage};
use oc_schema::event::SessionEvent;
use oc_schema::types::{FinishReason, SessionError, ToolContent};
use serde_json::Value;

use super::{
    Kind, Publisher, Settlement, as_record, content_filter_error, die, input_excerpt, stringify,
    tokens,
};

impl Publisher {
    /// Fold one provider event into durable events.
    /// `session.step.first-token`, once per step: the provider streamed its first output token.
    pub(super) async fn first_token(&self) -> anyhow::Result<()> {
        {
            let mut g = self.inner.lock();
            if g.first_token {
                return Ok(());
            }
            g.first_token = true;
        }
        let id = self.start_assistant().await?;
        self.commit(SessionEvent::StepFirstToken {
            session_id: self.session_id.clone(),
            assistant_message_id: id,
        })
    }

    pub async fn publish(self: &Arc<Self>, event: &LLMEvent) -> anyhow::Result<()> {
        // `beginsOutput`: the events that carry a step's first generated token, matching how the stream counts output.
        if matches!(
            event,
            LLMEvent::TextStart { .. }
                | LLMEvent::ReasoningStart { .. }
                | LLMEvent::ToolInputStart { .. }
                | LLMEvent::ToolInputError { .. }
                | LLMEvent::ToolCall { .. }
        ) {
            self.first_token().await?;
        }
        match event {
            LLMEvent::StepStart { .. } => {
                self.start_assistant().await?;
            }
            LLMEvent::TextStart {
                id,
                provider_metadata,
            } => {
                self.inner.lock().output_started = true;
                let ordinal = self.frag_start(Kind::Text, id, self.native(provider_metadata))?;
                self.publish_pending_deltas()?;
                let aid = self.start_assistant().await?;
                self.commit(SessionEvent::TextStarted {
                    session_id: self.session_id.clone(),
                    assistant_message_id: aid,
                    ordinal,
                })?;
            }
            LLMEvent::TextDelta {
                id,
                text,
                provider_metadata,
            } => {
                if !text.trim().is_empty() {
                    self.inner.lock().has_text = true;
                }
                self.frag_append(Kind::Text, id, text, self.native(provider_metadata))?
            }
            LLMEvent::TextEnd {
                id,
                text,
                provider_metadata,
            } => {
                if text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                    self.inner.lock().has_text = true;
                }
                self.frag_end(Kind::Text, id, self.native(provider_metadata), text.clone())?
            }
            LLMEvent::ReasoningStart {
                id,
                provider_metadata,
            } => {
                self.inner.lock().output_started = true;
                let native = self.native(provider_metadata);
                let ordinal = self.frag_start(Kind::Reasoning, id, native.clone())?;
                self.publish_pending_deltas()?;
                let aid = self.start_assistant().await?;
                self.commit(SessionEvent::ReasoningStarted {
                    session_id: self.session_id.clone(),
                    assistant_message_id: aid,
                    ordinal,
                    native,
                })?;
            }
            LLMEvent::ReasoningDelta {
                id,
                text,
                provider_metadata,
            } => self.frag_append(Kind::Reasoning, id, text, self.native(provider_metadata))?,
            LLMEvent::ReasoningEnd {
                id,
                text,
                provider_metadata,
            } => self.frag_end(
                Kind::Reasoning,
                id,
                self.native(provider_metadata),
                text.clone(),
            )?,
            LLMEvent::ToolInputStart {
                id,
                name,
                provider_executed,
                ..
            } => {
                self.inner.lock().output_started = true;
                self.start_tool_input(id, name, *provider_executed == Some(true))
                    .await?;
            }
            LLMEvent::ToolInputDelta { id, name, text, .. } => {
                self.check_name(id, name, "Tool input delta")?;
                if !self.frag_has(Kind::ToolInput, id) {
                    return Err(die(format!("Tool input delta after end: {id}")));
                }
                self.frag_append(Kind::ToolInput, id, text, None)?;
            }
            LLMEvent::ToolInputEnd { id, name, .. } => self.end_tool_input(id, name, None)?,
            LLMEvent::ToolInputError { id, name, raw, .. } => {
                self.tool_input_error(id, name, raw).await?
            }
            LLMEvent::ToolCall {
                id,
                name,
                input,
                provider_executed,
                provider_metadata,
                ..
            } => {
                self.tool_call(
                    id,
                    name,
                    input,
                    *provider_executed == Some(true),
                    provider_metadata,
                )
                .await?
            }
            LLMEvent::ToolResult {
                id,
                name,
                result,
                provider_executed,
                provider_metadata,
                ..
            } => self.tool_result(
                id,
                name,
                result,
                *provider_executed == Some(true),
                provider_metadata,
            )?,
            LLMEvent::ToolError {
                id,
                name,
                message,
                provider_metadata,
                ..
            } => self.tool_error(id, name, message, provider_metadata)?,
            LLMEvent::StepFinish {
                reason,
                usage,
                provider_metadata,
                ..
            } => self.step_finish(reason, usage, provider_metadata).await?,
            LLMEvent::Finish { .. } | LLMEvent::Media { .. } | LLMEvent::Compaction(_) => {}
            LLMEvent::ProviderError { message, .. } => {
                self.inner.lock().provider_failed = true;
                self.fail_assistant(SessionError::new("provider.unknown", message.clone()))
                    .await?;
            }
        }
        Ok(())
    }

    /// `tool-input-error`: the provider's input didn't parse; the call fails at the next flush.
    async fn tool_input_error(&self, id: &str, name: &str, raw: &str) -> anyhow::Result<()> {
        self.inner.lock().output_started = true;
        if !self.inner.lock().tools.contains_key(id) {
            self.start_tool_input(id, name, false).await?;
        }
        {
            let g = self.inner.lock();
            let t = &g.tools[id];
            if t.called || t.settled {
                return Err(die(format!(
                    "Malformed tool input after call settlement: {id}"
                )));
            }
            if t.name != name {
                return Err(die(format!(
                    "Tool input name changed for {id}: {} -> {name}",
                    t.name
                )));
            }
        }
        if self.frag_has(Kind::ToolInput, id) {
            self.end_tool_input(id, name, Some(raw.to_string()))?;
        }
        // The parser's final raw input may differ from streamed deltas; use it for the recovery excerpt.
        // The call fails at the next flush, once the finish reason tells a cut-off from invalid JSON.
        let mut g = self.inner.lock();
        let t = g
            .tools
            .get_mut(id)
            .expect("tool entry created earlier in this call");
        t.input = Some(input_excerpt(raw));
        t.malformed = true;
        Ok(())
    }

    async fn tool_call(
        &self,
        id: &str,
        name: &str,
        input: &Value,
        provider_executed: bool,
        provider_metadata: &Option<ProviderMetadata>,
    ) -> anyhow::Result<()> {
        self.inner.lock().output_started = true;
        if !self.inner.lock().tools.contains_key(id) {
            self.start_tool_input(id, name, provider_executed).await?;
        }
        if self.frag_has(Kind::ToolInput, id) {
            self.end_tool_input(id, name, None)?;
        }
        let executed = {
            let mut g = self.inner.lock();
            let t = g
                .tools
                .get_mut(id)
                .expect("tool entry created earlier in this call");
            if t.name != name {
                return Err(die(format!(
                    "Tool call name changed for {id}: {} -> {name}",
                    t.name
                )));
            }
            if t.called {
                return Err(die(format!("Duplicate tool call: {id}")));
            }
            t.called = true;
            t.provider_executed = provider_executed;
            t.provider_executed
        };
        self.commit(SessionEvent::ToolCalled {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            id: id.to_string(),
            input: as_record(input),
            executed,
            native: self.native(provider_metadata),
        })
    }

    /// `tool-result`: settles a called tool; a late error result for a settled call is ignored.
    fn tool_result(
        &self,
        id: &str,
        name: &str,
        result: &ToolResultValue,
        provider_executed: bool,
        provider_metadata: &Option<ProviderMetadata>,
    ) -> anyhow::Result<()> {
        let (executed, progress) = {
            let mut g = self.inner.lock();
            let Some(t) = g.tools.get_mut(id).filter(|t| t.called) else {
                return Err(die(format!("Tool result before call: {id}")));
            };
            if t.name != name {
                return Err(die(format!(
                    "Tool result name changed for {id}: {} -> {name}",
                    t.name
                )));
            }
            if t.settled {
                if matches!(result, ToolResultValue::Error(_)) {
                    return Ok(());
                }
                return Err(die(format!("Duplicate tool result: {id}")));
            }
            t.settled = true;
            crate::live_tool_metadata::clear(&self.assistant_message_id, Some(id));
            (provider_executed || t.provider_executed, t.progress.clone())
        };
        let native = self.native(provider_metadata);
        match result {
            ToolResultValue::Error(v) => self.commit(SessionEvent::ToolFailed {
                session_id: self.session_id.clone(),
                assistant_message_id: self.assistant_message_id.clone(),
                id: id.to_string(),
                error: SessionError::new("tool.execution", stringify(v)),
                content: None,
                metadata: progress,
                executed,
                native,
            })?,
            other => {
                let content = match other {
                    ToolResultValue::Content(c) if !c.is_empty() => {
                        serde_json::from_value(serde_json::to_value(c)?).unwrap_or_else(|_| {
                            vec![ToolContent::Text {
                                text: stringify(&serde_json::to_value(c).expect(
                                    "serializing a plain derived type to JSON cannot fail",
                                )),
                            }]
                        })
                    }
                    ToolResultValue::Json(v) | ToolResultValue::Text(v) => {
                        vec![ToolContent::Text { text: stringify(v) }]
                    }
                    ToolResultValue::Content(c) => vec![ToolContent::Text {
                        text: stringify(&serde_json::to_value(c)?),
                    }],
                    ToolResultValue::Error(_) => unreachable!(),
                };
                self.commit(SessionEvent::ToolSuccess {
                    session_id: self.session_id.clone(),
                    assistant_message_id: self.assistant_message_id.clone(),
                    id: id.to_string(),
                    content,
                    metadata: None,
                    executed,
                    native,
                })?
            }
        }
        Ok(())
    }

    fn tool_error(
        &self,
        id: &str,
        name: &str,
        message: &str,
        provider_metadata: &Option<ProviderMetadata>,
    ) -> anyhow::Result<()> {
        let (executed, progress) = {
            let mut g = self.inner.lock();
            let Some(t) = g.tools.get_mut(id).filter(|t| t.called) else {
                return Err(die(format!("Tool error before call: {id}")));
            };
            if t.name != name {
                return Err(die(format!(
                    "Tool error name changed for {id}: {} -> {name}",
                    t.name
                )));
            }
            if t.settled {
                return Err(die(format!("Duplicate tool error: {id}")));
            }
            t.settled = true;
            (t.provider_executed, t.progress.clone())
        };
        let kind = if message == format!("Unknown tool: {name}") {
            "tool.unknown"
        } else {
            "tool.execution"
        };
        self.commit(SessionEvent::ToolFailed {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            id: id.to_string(),
            error: SessionError::new(kind, message.to_string()),
            content: None,
            metadata: progress,
            executed,
            native: self.native(provider_metadata),
        })
    }

    /// `finish-step`: records the step's settlement; a content-filter finish fails the assistant message.
    async fn step_finish(
        &self,
        reason: &FinishReasonDetails,
        usage: &Option<Usage>,
        provider_metadata: &Option<ProviderMetadata>,
    ) -> anyhow::Result<()> {
        self.flush_fragments()?;
        {
            let mut g = self.inner.lock();
            if g.settlement.is_some() {
                return Err(die("Duplicate step finish".into()));
            }
            g.settlement = Some(Settlement {
                finish: reason.normalized,
                raw_finish: reason.raw.clone(),
                native: self.native(provider_metadata),
                tokens: tokens(usage.as_ref()),
                cost: usage.as_ref().and_then(|u| u.cost),
            });
        }
        if reason.normalized == FinishReason::ContentFilter {
            self.inner.lock().provider_failed = true;
            self.fail_assistant(content_filter_error(
                "Provider blocked the response",
                reason.category.as_deref(),
                reason.explanation.as_deref(),
            ))
            .await?;
        }
        Ok(())
    }
}
