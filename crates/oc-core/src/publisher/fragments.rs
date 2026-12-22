//! Streaming text and reasoning fragments: deltas, pending batches, and flushing.

use std::sync::Arc;

use oc_schema::event::SessionEvent;
use oc_schema::types::Metadata;
use serde_json::json;

use super::{DELTA_BATCH, Fragment, InputFailure, Kind, Publisher, die, input_excerpt, merge};

impl Publisher {
    // ----- fragments -----

    pub(super) fn frag_name(k: Kind) -> &'static str {
        match k {
            Kind::Text => "text",
            Kind::Reasoning => "reasoning",
            Kind::ToolInput => "tool input",
        }
    }

    pub(super) fn frag_start(
        &self,
        k: Kind,
        id: &str,
        native: Option<Metadata>,
    ) -> anyhow::Result<u32> {
        let mut g = self.inner.lock();
        let f = g.frags(k);
        if f.chunks.contains_key(id) {
            return Err(die(format!("Duplicate {} start: {id}", Self::frag_name(k))));
        }
        if k != Kind::ToolInput && !f.chunks.is_empty() {
            return Err(die(format!(
                "{} start before end: {id}",
                Self::frag_name(k)
            )));
        }
        let ordinal = f.next;
        f.next += 1;
        f.chunks.insert(
            id.into(),
            Fragment {
                ordinal,
                values: String::new(),
                pending: String::new(),
                timer: false,
                native,
            },
        );
        Ok(ordinal)
    }

    pub(super) fn publish_delta(&self, k: Kind, id: &str) -> anyhow::Result<()> {
        if k == Kind::ToolInput {
            return Ok(());
        }
        let (value, ordinal) = {
            let mut g = self.inner.lock();
            let Some(c) = g.frags(k).chunks.get_mut(id) else {
                return Err(die(format!(
                    "{} delta before start: {id}",
                    Self::frag_name(k)
                )));
            };
            if c.pending.is_empty() {
                return Ok(());
            }
            (std::mem::take(&mut c.pending), c.ordinal)
        };
        let kind = if k == Kind::Text {
            "session.text.delta"
        } else {
            "session.reasoning.delta"
        };
        self.bus.publish_session_ephemeral(
            &self.session_id,
            kind,
            json!({"sessionID": self.session_id, "assistantMessageID": self.current_id()?, "ordinal": ordinal, "delta": value}),
        );
        Ok(())
    }

    pub(super) fn frag_append(
        self: &Arc<Self>,
        k: Kind,
        id: &str,
        value: &str,
        native: Option<Metadata>,
    ) -> anyhow::Result<()> {
        let spawn = {
            let mut g = self.inner.lock();
            let Some(c) = g.frags(k).chunks.get_mut(id) else {
                return Err(die(format!(
                    "{} delta before start: {id}",
                    Self::frag_name(k)
                )));
            };
            c.values.push_str(value);
            if k != Kind::ToolInput {
                c.pending.push_str(value);
            }
            if native.is_some() {
                c.native = merge(c.native.take(), native);
            }
            let spawn = !c.pending.is_empty() && !c.timer;
            if spawn {
                c.timer = true;
            }
            spawn
        };
        if spawn {
            // Publish the leading chunk immediately, then batch subsequent chunks (#72486).
            self.publish_delta(k, id)?;
            let this = self.clone();
            let id = id.to_string();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(DELTA_BATCH).await;
                    let more = {
                        let mut g = this.inner.lock();
                        matches!(
                            g.frags(k).chunks.get(&id),
                            Some(c) if c.timer && !c.pending.is_empty()
                        )
                    };
                    if !more {
                        break;
                    }
                    let _ = this.publish_delta(k, &id);
                }
                if let Some(c) = this.inner.lock().frags(k).chunks.get_mut(&id) {
                    c.timer = false;
                }
            });
        }
        Ok(())
    }

    pub(super) fn frag_end(
        &self,
        k: Kind,
        id: &str,
        native: Option<Metadata>,
        value: Option<String>,
    ) -> anyhow::Result<()> {
        {
            let mut g = self.inner.lock();
            let Some(c) = g.frags(k).chunks.get_mut(id) else {
                return Err(die(format!(
                    "{} end before start: {id}",
                    Self::frag_name(k)
                )));
            };
            c.timer = false;
        }
        self.publish_delta(k, id)?;
        let frag = self
            .inner
            .lock()
            .frags(k)
            .chunks
            .shift_remove(id)
            .expect("fragment checked present earlier in this call");
        let text = value.unwrap_or(frag.values);
        let native = if native.is_none() {
            frag.native
        } else {
            merge(frag.native, native)
        };
        match k {
            Kind::Text => self.commit(SessionEvent::TextEnded {
                session_id: self.session_id.clone(),
                assistant_message_id: self.current_id()?,
                ordinal: frag.ordinal,
                text,
                native,
            }),
            Kind::Reasoning => self.commit(SessionEvent::ReasoningEnded {
                session_id: self.session_id.clone(),
                assistant_message_id: self.current_id()?,
                ordinal: frag.ordinal,
                text,
                native,
            }),
            Kind::ToolInput => {
                match self.inner.lock().tools.get_mut(id) {
                    None => return Err(die(format!("Tool input end before start: {id}"))),
                    // Keep a bounded excerpt for recovery errors; the full argument text is persisted below.
                    Some(t) => t.input = Some(input_excerpt(&text)),
                }
                self.commit(SessionEvent::ToolInputEnded {
                    session_id: self.session_id.clone(),
                    assistant_message_id: self.assistant_message_id.clone(),
                    id: id.into(),
                    text,
                })
            }
        }
    }

    pub(super) fn frag_has(&self, k: Kind, id: &str) -> bool {
        self.inner.lock().frags(k).chunks.contains_key(id)
    }

    pub(super) fn publish_pending(&self, k: Kind) -> anyhow::Result<()> {
        let ids: Vec<String> = {
            let mut g = self.inner.lock();
            let f = g.frags(k);
            for c in f.chunks.values_mut() {
                c.timer = false;
            }
            f.chunks.keys().cloned().collect()
        };
        for id in ids {
            self.publish_delta(k, &id)?;
        }
        Ok(())
    }

    pub(super) fn publish_pending_deltas(&self) -> anyhow::Result<()> {
        self.publish_pending(Kind::Text)?;
        self.publish_pending(Kind::Reasoning)
    }

    pub(super) fn flush_fragments(&self) -> anyhow::Result<()> {
        for k in [Kind::Text, Kind::Reasoning, Kind::ToolInput] {
            let ids: Vec<String> = self.inner.lock().frags(k).chunks.keys().cloned().collect();
            for id in ids {
                self.frag_end(k, &id, None, None)?;
            }
        }
        Ok(())
    }

    /// Ends open fragments, then fails calls whose arguments did not parse. The finish reason distinguishes
    /// invalid JSON from arguments cut off by the output limit.
    pub fn flush(&self) -> anyhow::Result<()> {
        self.flush_fragments()?;
        let ids: Vec<String> = self
            .inner
            .lock()
            .tools
            .iter()
            .filter(|(_, t)| t.malformed && !t.settled)
            .map(|(k, _)| k.clone())
            .collect();
        for id in ids {
            self.fail_tool_input(&id, InputFailure::Malformed)?;
        }
        Ok(())
    }
}
