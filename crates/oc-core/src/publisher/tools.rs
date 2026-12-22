//! Tool part lifecycle: tool input streaming, failures, progress, execution, and results.

use oc_schema::event::SessionEvent;
use oc_schema::types::{FinishReason, Metadata, SessionError, TokenUsage, ToolContent};
use serde_json::{Value, json};

use super::{InputFailure, Kind, Publisher, StepRecord, ToolSt, die, input_failure};

impl Publisher {
    pub(super) fn fail_tool_input(&self, id: &str, reason: InputFailure) -> anyhow::Result<bool> {
        let error = {
            let g = self.inner.lock();
            let length = g
                .settlement
                .as_ref()
                .is_some_and(|s| s.finish == FinishReason::Length);
            input_failure(
                g.tools.get(id).and_then(|t| t.input.as_ref()),
                if length { InputFailure::Length } else { reason },
            )
        };
        self.fail_tool(id, error, None)
    }

    /// `failIncompleteTools`: calls whose arguments never completed.
    pub fn fail_incomplete_tools(&self) -> anyhow::Result<()> {
        let ids: Vec<String> = self
            .inner
            .lock()
            .tools
            .iter()
            .filter(|(_, t)| !t.called && !t.settled)
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            self.fail_tool_input(&id, InputFailure::Incomplete)?;
        }
        Ok(())
    }

    // ----- tools -----

    pub(super) async fn start_tool_input(
        &self,
        id: &str,
        name: &str,
        provider_executed: bool,
    ) -> anyhow::Result<()> {
        if self.inner.lock().tools.contains_key(id) {
            return Err(die(format!("Duplicate tool input start: {id}")));
        }
        self.start_assistant().await?;
        self.inner.lock().tools.insert(
            id.into(),
            ToolSt {
                name: name.into(),
                called: false,
                settled: false,
                provider_executed,
                progress: None,
                input: None,
                malformed: false,
            },
        );
        self.frag_start(Kind::ToolInput, id, None)?;
        self.publish_pending_deltas()?;
        self.commit(SessionEvent::ToolInputStarted {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            id: id.into(),
            name: name.into(),
        })
    }

    pub(super) fn check_name(&self, id: &str, name: &str, what: &str) -> anyhow::Result<()> {
        let g = self.inner.lock();
        let Some(t) = g.tools.get(id) else {
            return Err(die(format!("{what} before start: {id}")));
        };
        if t.name != name {
            return Err(die(format!(
                "{what} name changed for {id}: {} -> {name}",
                t.name
            )));
        }
        Ok(())
    }

    pub(super) fn end_tool_input(
        &self,
        id: &str,
        name: &str,
        value: Option<String>,
    ) -> anyhow::Result<()> {
        self.check_name(id, name, "Tool input")?;
        if !self.frag_has(Kind::ToolInput, id) {
            return Err(die(format!("Duplicate tool input end: {id}")));
        }
        self.frag_end(Kind::ToolInput, id, None, value)
    }

    pub(super) fn failure_metadata(
        progress: &Option<Metadata>,
        metadata: Option<Metadata>,
    ) -> Option<Metadata> {
        match (progress.clone(), metadata) {
            (None, m) => m,
            (Some(p), None) => Some(p),
            (Some(mut p), Some(m)) => {
                p.extend(m);
                Some(p)
            }
        }
    }

    pub fn fail_tool(
        &self,
        id: &str,
        error: SessionError,
        metadata: Option<Metadata>,
    ) -> anyhow::Result<bool> {
        let (error, meta, executed) = {
            let mut g = self.inner.lock();
            let Some(t) = g.tools.get_mut(id) else {
                return Ok(false);
            };
            if t.settled {
                return Ok(false);
            }
            t.settled = true;
            crate::live_tool_metadata::clear(&self.assistant_message_id, Some(id));
            let child = t
                .progress
                .as_ref()
                .and_then(|p| p.get("sessionID"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let error = match child {
                Some(c) if t.name == "subagent" && error.kind == "aborted" => SessionError {
                    message: format!("{} (sessionID: {c})", error.message),
                    ..error
                },
                _ => error,
            };
            (
                error,
                Self::failure_metadata(&t.progress, metadata),
                t.provider_executed,
            )
        };
        self.commit(SessionEvent::ToolFailed {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            id: id.into(),
            error,
            content: None,
            metadata: meta,
            executed,
            native: None,
        })?;
        Ok(true)
    }

    /// mode: "all" | "hosted" | "uncalled"
    pub fn fail_unsettled_tools(&self, error: &SessionError, mode: &str) -> anyhow::Result<bool> {
        let ids: Vec<String> = self
            .inner
            .lock()
            .tools
            .iter()
            .filter(|(_, t)| {
                !(t.settled
                    || (mode == "hosted" && !t.provider_executed)
                    || (mode == "uncalled" && t.called))
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut failed = false;
        for id in ids {
            failed = self.fail_tool(&id, error.clone(), None)? || failed;
        }
        Ok(failed)
    }

    pub async fn fail_assistant(&self, error: SessionError) -> anyhow::Result<()> {
        self.flush()?;
        self.fail_unsettled_tools(&error, "uncalled")?;
        self.start_assistant().await?;
        let mut g = self.inner.lock();
        if g.failure.is_none() {
            g.failure = Some(error);
        }
        Ok(())
    }

    pub async fn publish_step_failure(
        &self,
        cost: Option<f64>,
        tokens: Option<TokenUsage>,
        snapshot: Option<String>,
        files: Option<Vec<String>>,
    ) -> anyhow::Result<()> {
        let (failure, settlement) = {
            let g = self.inner.lock();
            (g.failure.clone(), g.settlement.clone())
        };
        let Some(error) = failure else { return Ok(()) };
        let id = self.start_assistant().await?;
        self.commit(SessionEvent::StepFailed {
            session_id: self.session_id.clone(),
            assistant_message_id: id,
            error,
            finish: settlement
                .as_ref()
                .filter(|s| s.finish == FinishReason::ContentFilter)
                .map(|s| s.finish),
            raw_finish: settlement.as_ref().and_then(|s| s.raw_finish.clone()),
            native: settlement.as_ref().and_then(|s| s.native.clone()),
            cost,
            tokens,
            snapshot,
            files,
        })
    }

    pub fn progress(&self, id: &str, update: Metadata) -> anyhow::Result<()> {
        {
            let mut g = self.inner.lock();
            match g.tools.get_mut(id) {
                Some(t) if t.called && !t.settled => t.progress = Some(update.clone()),
                _ => return Err(die(format!("Tool progress outside running call: {id}"))),
            }
        }
        crate::live_tool_metadata::set(&self.assistant_message_id, id, update.clone());
        self.bus.publish_session_ephemeral(
            &self.session_id,
            "session.tool.progress",
            json!({"sessionID": self.session_id, "assistantMessageID": self.assistant_message_id, "id": id, "metadata": update}),
        );
        Ok(())
    }

    /// Terminal success for a locally executed tool.
    pub fn tool_execution(
        &self,
        id: &str,
        name: &str,
        content: Vec<ToolContent>,
        metadata: Option<Metadata>,
    ) -> anyhow::Result<()> {
        let executed = {
            let mut g = self.inner.lock();
            let Some(t) = g.tools.get_mut(id).filter(|t| t.called) else {
                return Err(die(format!("Tool execution before call: {id}")));
            };
            if t.name != name {
                return Err(die(format!(
                    "Tool execution name changed for {id}: {} -> {name}",
                    t.name
                )));
            }
            if t.settled {
                return Err(die(format!("Duplicate tool execution: {id}")));
            }
            t.settled = true;
            crate::live_tool_metadata::clear(&self.assistant_message_id, Some(id));
            t.provider_executed
        };
        if content.is_empty() {
            return Err(die(format!("Tool execution has no content: {id}")));
        }
        self.commit(SessionEvent::ToolSuccess {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            id: id.into(),
            content,
            metadata,
            executed,
            native: None,
        })
    }

    pub fn tool_name(&self, id: &str) -> Option<String> {
        self.inner.lock().tools.get(id).map(|t| t.name.clone())
    }

    pub fn record(&self) -> StepRecord {
        let g = self.inner.lock();
        StepRecord {
            output_started: g.output_started,
            has_visible_output: g.has_text || !g.tools.is_empty(),
            provider_failed: g.provider_failed,
            failure: g.failure.clone(),
            finish: g.settlement.clone(),
            needs_continuation: g
                .tools
                .values()
                .any(|t| !t.provider_executed && (t.called || t.settled)),
        }
    }
}
