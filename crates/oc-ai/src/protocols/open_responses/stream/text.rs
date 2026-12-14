//! [`ResponsesParser`] handling of output text and reasoning summary deltas.

use super::{PartStatus, ResponsesParser};
use crate::types::{LLMEvent, ProviderMetadata};
use serde_json::{Value, json};

impl ResponsesParser {
    pub(super) fn on_output_text_delta(
        &mut self,
        delta: Option<&str>,
        id: &str,
        events: &mut Vec<LLMEvent>,
    ) {
        let Some(delta) = delta.filter(|d| !d.is_empty()) else {
            return;
        };
        let Some((mid, phase)) = self.message.clone() else {
            return;
        };
        if mid != id {
            return;
        }
        let meta = self.text_meta(id, &phase);
        self.lifecycle.text_start(events, id, Some(meta));
        self.lifecycle.text_delta(events, id, delta, None);
    }

    pub(super) fn on_output_text_done(
        &mut self,
        text: Option<&str>,
        id: &str,
        events: &mut Vec<LLMEvent>,
    ) {
        if self.message.as_ref().map(|m| m.0 == id).unwrap_or(false) {
            if self.lifecycle.is_text_open(id) || text.is_none() {
                return;
            }
            self.on_output_text_delta(text, id, events);
            return;
        }
        self.lifecycle.text_end(events, id, None, None);
    }

    pub(super) fn reasoning_meta(&self, id: &str, encrypted: Option<&Value>) -> ProviderMetadata {
        self.pm(json!({"itemId": id, "reasoningEncryptedContent": encrypted.cloned().unwrap_or(Value::Null)}))
    }

    pub(super) fn start_summary_part(
        &mut self,
        item_id: &str,
        index: i64,
        events: &mut Vec<LLMEvent>,
    ) {
        let Some(item) = self.reasoning_items.get(item_id).cloned() else {
            return;
        };
        if index == 0 || item.parts.contains_key(&index) {
            return;
        }
        for (i, status) in &item.parts {
            if *status != PartStatus::Concluded {
                let meta = self.pm(json!({"itemId": item_id}));
                self.lifecycle
                    .reasoning_end(events, &format!("{item_id}:{i}"), Some(meta), None);
            }
        }
        let meta = self.reasoning_meta(item_id, item.encrypted.as_ref());
        self.lifecycle
            .reasoning_start(events, &format!("{item_id}:{index}"), Some(meta));
        let entry = self
            .reasoning_items
            .get_mut(item_id)
            .expect("item was fetched from reasoning_items above");
        for status in entry.parts.values_mut() {
            *status = PartStatus::Concluded;
        }
        entry.parts.insert(index, PartStatus::Active);
    }

    pub(super) fn on_reasoning_delta(
        &mut self,
        event: &Value,
        item_id: &str,
        delta: Option<&str>,
        events: &mut Vec<LLMEvent>,
    ) {
        let Some(delta) = delta.filter(|d| !d.is_empty()) else {
            return;
        };
        let Some(item) = self.reasoning_items.get(item_id) else {
            return;
        };
        let index = event
            .get("summary_index")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if item.parts.get(&index) == Some(&PartStatus::Concluded) {
            return;
        }
        self.start_summary_part(item_id, index, events);
        if !self.reasoning_items.contains_key(item_id) {
            return;
        }
        self.lifecycle
            .reasoning_delta(events, &format!("{item_id}:{index}"), delta, None);
        self.reasoning_items
            .get_mut(item_id)
            .expect("item was checked to exist above")
            .delta_indexes
            .insert(index);
    }

    pub(super) fn on_reasoning_done(
        &mut self,
        event: &Value,
        item_id: &str,
        events: &mut Vec<LLMEvent>,
    ) {
        let Some(item) = self.reasoning_items.get(item_id) else {
            return;
        };
        let Some(text) = event.get("text").and_then(Value::as_str) else {
            return;
        };
        let index = event
            .get("summary_index")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if item.delta_indexes.contains(&index) {
            return;
        }
        self.on_reasoning_delta(event, item_id, Some(text), events);
    }
}
