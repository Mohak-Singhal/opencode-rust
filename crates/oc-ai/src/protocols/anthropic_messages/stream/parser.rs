//! Block/message-delta handling for the Anthropic Messages stream
//! [`Parser`] (extracted from `stream.rs`; behavior-neutral relocation).

use serde_json::{Value, json};

use super::super::ADAPTER;
use super::{
    Parser, STREAM_DELTA_TYPES, map_finish_reason, map_usage, merge_usage, pm, valid_delta,
};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::encode;
use crate::types::{CompactionPart, FinishReason, FinishReasonDetails, LLMEvent};

impl Parser {
    pub(super) fn on_block_delta(
        &mut self,
        event: &Value,
        index: Option<i64>,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        let delta = event
            .get("delta")
            .filter(|d| d.is_object())
            .ok_or_else(|| self.invalid_event(event))?;
        if let Some(t) = delta.get("type").and_then(Value::as_str)
            && !STREAM_DELTA_TYPES.contains(&t)
        {
            return Ok(());
        }
        if !valid_delta(delta) {
            return Err(self.invalid_event(event));
        }
        let dtype = delta.get("type").and_then(Value::as_str).unwrap_or("");
        let s = |k: &str| delta.get(k).and_then(Value::as_str);
        match dtype {
            "compaction_delta" => {
                let valid = index
                    .map(|i| self.compactions.contains_key(&i))
                    .unwrap_or(false);
                let content = delta.get("content");
                if !valid || content.is_none() {
                    return Err(AIError::invalid_output(
                        ADAPTER,
                        "Compaction delta is missing its block or content",
                    ));
                }
                self.compactions.insert(
                    index.expect("valid implies index is Some"),
                    content.and_then(Value::as_str).map(String::from),
                );
            }
            "text_delta" => {
                if let Some(text) = s("text").filter(|t| !t.is_empty()) {
                    let id = format!("text-{}", index.unwrap_or(0));
                    if self.lifecycle.is_text_open(&id) {
                        self.lifecycle.text_delta(events, &id, text, None);
                    }
                }
            }
            "thinking_delta" => {
                if let Some(text) = s("thinking").filter(|t| !t.is_empty()) {
                    let id = format!("reasoning-{}", index.unwrap_or(0));
                    if self.lifecycle.is_reasoning_open(&id) {
                        self.lifecycle.reasoning_delta(events, &id, text, None);
                    }
                }
            }
            "signature_delta" => {
                if let Some(sig) = s("signature").filter(|t| !t.is_empty()) {
                    let i = index.unwrap_or(0);
                    if self.lifecycle.is_reasoning_open(&format!("reasoning-{i}")) {
                        self.signatures.insert(i, sig.into());
                    }
                }
            }
            "input_json_delta" => {
                if let (Some(i), Some(partial)) =
                    (index, s("partial_json").filter(|p| !p.is_empty()))
                    && self.tools.contains(&i.into())
                {
                    let mut out = vec![];
                    self.tools.append_existing(
                        i,
                        partial,
                        "Anthropic Messages tool argument delta is missing its tool call",
                        &mut out,
                    )?;
                    if !out.is_empty() {
                        self.lifecycle.step_start(events);
                    }
                    events.extend(out);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn on_block_stop(
        &mut self,
        index: Option<i64>,
        events: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        let Some(index) = index else {
            return Ok(());
        };
        if let Some(content) = self.compactions.remove(&index) {
            self.lifecycle.step_start(events);
            events.push(LLMEvent::Compaction(CompactionPart {
                provider: self.provider.clone(),
                id: None,
                encrypted: None,
                text: Some(content),
            }));
            return Ok(());
        }
        let mut out = vec![];
        self.tools.finish(index, &mut out)?;
        let signature = self.signatures.remove(&index);
        if !out.is_empty() {
            self.lifecycle.step_start(events);
        } else {
            self.lifecycle
                .text_end(events, &format!("text-{index}"), None, None);
            self.lifecycle.reasoning_end(
                events,
                &format!("reasoning-{index}"),
                signature.map(|s| pm(&self.key, json!({"signature": s}))),
                None,
            );
        }
        events.extend(out);
        Ok(())
    }

    pub(super) fn on_message_delta(&mut self, event: &Value) -> Result<(), AIError> {
        let Some(d) = event.get("delta").filter(|d| valid_delta(d)) else {
            return Err(self.invalid_event(event));
        };
        let usage = map_usage(event.get("usage"), &self.key, Some(event));
        self.usage = merge_usage(self.usage.take(), usage, &self.key);
        if let Some(stop) = d.get("stop_reason").and_then(Value::as_str) {
            let metadata = match d.get("stop_sequence").and_then(Value::as_str) {
                Some(seq) => Some(pm(&self.key, json!({"stopSequence": seq}))),
                None => self.pending_finish.as_ref().and_then(|p| p.1.clone()),
            };
            let details = d.get("stop_details");
            let category = details
                .and_then(|x| x.get("category"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let explanation = details
                .and_then(|x| x.get("explanation"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            self.pending_finish = Some((
                FinishReasonDetails {
                    normalized: map_finish_reason(stop),
                    raw: Some(stop.into()),
                    category: category.map(String::from),
                    explanation: explanation.map(String::from),
                },
                metadata,
            ));
        }
        Ok(())
    }

    pub(super) fn on_message_stop(&mut self, events: &mut Vec<LLMEvent>) -> Result<(), AIError> {
        if !self.compactions.is_empty() {
            return Err(AIError::invalid_output(
                ADAPTER,
                "Response ended with an incomplete compaction block",
            ));
        }
        let mut out = vec![];
        self.tools.finish_all(&mut out)?;
        if !out.is_empty() {
            self.lifecycle.step_start(events);
        }
        events.extend(out);
        let signatures = std::mem::take(&mut self.signatures);
        for (index, sig) in signatures {
            self.lifecycle.reasoning_end(
                events,
                &format!("reasoning-{index}"),
                Some(pm(&self.key, json!({"signature": sig}))),
                None,
            );
        }
        let (reason, metadata) = self
            .pending_finish
            .clone()
            .unwrap_or((FinishReasonDetails::new(FinishReason::Unknown), None));
        self.lifecycle
            .finish(events, reason, self.usage.clone(), metadata);
        Ok(())
    }

    pub(super) fn stream_error(&self, event: &Value) -> AIError {
        let error = event.get("error");
        let t = error
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let m = error
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let message = match (t, m) {
            (Some(t), Some(m)) => format!("{t}: {m}"),
            (None, Some(m)) => m.into(),
            (Some(t), None) => t.into(),
            _ => "Anthropic Messages stream error".into(),
        };
        classify_provider_failure(ProviderFailure::new(message).raw_body(encode(event)))
    }
}
