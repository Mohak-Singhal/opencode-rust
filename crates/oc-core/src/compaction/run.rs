//! One compaction run: preparing the request, summarizing, and publishing the result.

use std::sync::Arc;
use std::sync::atomic::AtomicU8;

use oc_ai::catalog::ResolvedModel;
use oc_ai::route::transport::HttpHook;
use oc_ai::types::GenerationOptions;
use oc_ai::{AIError, LLMRequest};
use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::types::{Metadata, SessionError, TokenUsage};
use parking_lot::Mutex;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{
    CACHE_LIFETIME, CompactOutcome, LEGACY_HEADING, NUDGE, PRECOMPUTED_TAIL_SHARE, Trigger,
    build_prompt_with_jobs,
};
use crate::bus::Durable1;
use crate::compaction::estimate::{
    PromptView, estimate_prompt_view, has_measured_prompt, previous_compaction, previous_summary,
    summary_room, token_estimate,
};
use crate::compaction::flatten::{fit_output, metadata_key, split_conversation, without_tail};
use crate::compaction::subagents::{collect_compaction_background, collect_compaction_subagents};
use crate::recent_text::message_to_text;
use crate::runner::{Engine, Loaded};

pub(super) enum Fail {
    /// A reply or condition that cannot be used; never retried.
    Failure(SessionError),
    /// A provider error, handled by `deliver`.
    Ai(AIError),
    Defect(anyhow::Error),
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail::Defect(e)
    }
}

pub(super) fn failure(kind: &str, message: &str) -> Fail {
    Fail::Failure(SessionError::new(kind, message))
}

/// A summary fills `text`, and references the messages it keeps verbatim with `metadata.keepID`; history
/// rebuilds their text from that. A native compaction fills `native.messages` with its replacement window.
pub(super) struct Res {
    pub(super) text: String,
    pub(super) native: Option<Metadata>,
    pub(super) metadata: Option<Metadata>,
}

pub(super) struct Streamed {
    pub(super) text: String,
}

pub(super) enum Mode {
    Summary { prompt: String },
    Native,
}

/// A summary run off the critical path: it covers only `messages`, streams no deltas, and bills into `usage`.
pub(super) struct Background {
    pub(super) messages: Vec<Message>,
    pub(super) usage: Arc<Mutex<Vec<(f64, TokenUsage)>>>,
}

/// A background summary of everything before `keep_id`, held until automatic compaction is due.
pub struct Precomputed {
    pub(super) first_id: Option<String>,
    pub(super) keep_id: String,
    /// The longest tail since `keep_id` that compaction still accepts beside this summary.
    pub(super) tail_limit: i64,
    /// Background summaries that failed since the last compaction, this one included once it has.
    pub(super) failures: u32,
    pub(super) usage: Arc<Mutex<Vec<(f64, TokenUsage)>>>,
    /// 0 running, 1 succeeded, 2 failed.
    pub(super) state: Arc<AtomicU8>,
    pub(super) task: tokio::task::JoinHandle<Result<Res, Fail>>,
}

impl Precomputed {
    /// Stops the background work (`Fiber.interrupt`).
    pub fn cancel(&self) {
        self.task.abort();
    }
}

/// Aborts a held summary that is dropped while waited for (an interrupted compaction).
pub(super) struct AbortOnDrop(pub(super) tokio::task::JoinHandle<Result<Res, Fail>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `heldIndex`: where the messages kept beside a held summary start, or `None` when the summary no longer describes
/// this conversation: a compaction or revert since replaced its start. A summary is plain text, so a model or
/// instructions change keeps it (2.3.1).
pub(super) fn held_index(held: &Precomputed, messages: &[Message]) -> Option<usize> {
    if held.first_id.as_deref() != messages.first().map(Message::id) {
        return None;
    }
    messages.iter().position(|m| m.id() == held.keep_id)
}

/// `tailTokens`: estimated text a swapped-in summary keeps verbatim, every message from `index` on.
pub(super) fn tail_tokens(messages: &[Message], index: usize) -> i64 {
    let text: Vec<String> = messages[index..]
        .iter()
        .map(message_to_text)
        .filter(|t| !t.is_empty())
        .collect();
    token_estimate(&text.join("\n\n")) as i64
}

/// `tailLimit(budget)`
pub(super) fn tail_limit(budget: i64) -> i64 {
    (budget as f64 * PRECOMPUTED_TAIL_SHARE).floor() as i64
}

/// `promptTokens(tokens)`: everything the provider read for a prompt.
pub(super) fn prompt_tokens(tokens: &oc_schema::TokenUsage) -> u64 {
    tokens.input + tokens.cache.read + tokens.cache.write
}

/// `cacheLifetime(ttl)`: milliseconds a prompt cache entry lives, from a `cache.ttl` such as "5m" or "1h".
pub fn cache_lifetime(ttl: Option<&str>) -> i64 {
    let parsed = ttl.and_then(|ttl| {
        let digits = ttl
            .find(|c: char| !c.is_ascii_digit())
            .filter(|end| *end > 0)?;
        let unit = match &ttl[digits..] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return None,
        };
        // `Number(match[1])`: a huge count is a float, never an overflow.
        Some((ttl[..digits].parse::<f64>().ok()? * unit as f64).min(i64::MAX as f64) as i64)
    });
    parsed.unwrap_or(CACHE_LIFETIME)
}

/// The conversation as the runner would send it, after request hooks (`Prepared`).
pub(super) struct Prepared {
    pub(super) request: LLMRequest,
    /// The `session.http.*` middleware.
    pub(super) http: Option<Arc<dyn HttpHook>>,
    /// A compaction hook supplied the summary itself, so no model call happens.
    pub(super) result: Option<String>,
}

pub(super) struct Run<'a> {
    pub(super) engine: &'a Engine,
    pub(super) loaded: &'a Loaded,
    /// The model the compaction runs on (the compaction agent's model, or the session's).
    pub(super) model: &'a ResolvedModel,
    pub(super) trigger: &'a Trigger,
    pub(super) session_id: String,
    pub(super) cancel: CancellationToken,
    /// Each model call is billed as soon as it finishes; the compaction's message shows the total.
    pub(super) spent: Mutex<Option<(f64, TokenUsage)>>,
    /// A background summary (`precompute`).
    pub(super) background: Option<Background>,
    pub(super) keep: u64,
}

impl Run<'_> {
    /// The messages the summary covers.
    pub(super) fn messages(&self) -> &[Message] {
        self.background
            .as_ref()
            .map(|b| b.messages.as_slice())
            .unwrap_or(&self.loaded.messages)
    }

    pub(super) fn add_spent(&self, cost: f64, tokens: &TokenUsage) {
        let mut g = self.spent.lock();
        match g.as_mut() {
            Some((c, t)) => {
                *c += cost;
                t.add(tokens);
            }
            None => *g = Some((cost, *tokens)),
        }
    }

    pub(super) fn spend(&self, cost: f64, tokens: TokenUsage) -> anyhow::Result<()> {
        match &self.background {
            // A background summary keeps its own total until a compaction takes it.
            Some(background) => background.usage.lock().push((cost, tokens)),
            None => self.add_spent(cost, &tokens),
        }
        self.engine
            .app
            .bus
            .commit_one(SessionEvent::UsageRecorded {
                session_id: self.session_id.clone(),
                source: "compaction".into(),
                cost,
                tokens,
            })?;
        Ok(())
    }

    /// The conversation as the runner would send it, after request hooks. The output limit leaves room for
    /// `budget`, the most `deliver` sends; the request prepared here can be larger when the conversation overshot
    /// the threshold, and is only shrunk to fit after hooks have seen it.
    pub(super) async fn prepare(
        &self,
        messages: &[Message],
        budget: i64,
    ) -> Result<Prepared, Fail> {
        let (mut req, names) = self.engine.request(self.loaded, false);
        let model = self.model;
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        req.model = model.language_model.clone();
        req.system = crate::prompt::system_request(
            crate::prompt::system_parts(
                self.loaded.sel.agent.system.as_deref(),
                &names,
                &crate::prompt::ModelIdentity::of(&model.model),
                &self.loaded.initial,
            ),
            &self.loaded.initial,
            &self.loaded.rendered,
        );
        let key = metadata_key(model);
        let lowered = crate::lower::to_request_messages(messages, &model.model_ref(), Some(&key));
        req.messages = lowered;
        req.tool_choice = None;
        let max = crate::prompt::output_limit(
            model.output_limit().max(0) as u64,
            model.context_limit().max(0) as u64,
            Some((budget.max(0) as u64, 0)),
            0.0,
        );
        req.generation = Some(GenerationOptions {
            max_tokens: Some(max as f64),
            ..Default::default()
        });
        // `session.compaction` may shape the request or provide the summary (`result`).
        let shaped = crate::plugin_request::shape(
            &self.engine.app.plugins,
            &self.loaded.sel.location.key,
            crate::plugin_request::Kind::Compaction,
            &self.session_id,
            &self.loaded.sel.agent.id,
            &self.model.model_ref(),
            &mut req,
            None,
            self.loaded.sel.agent.system.as_deref(),
        )
        .await
        .map_err(|e| Fail::Failure(SessionError::new("unknown", e.to_string())))?;
        // The model-facing compaction hook may add multimodal parts. Transform
        // unsupported content and bound images only after it has shaped the request.
        let rules = crate::unsupported_media::MediaRules {
            input: &model.capabilities().input,
            provider: &model.model.provider_id,
            protocol: Some(req.model.route.protocol.id()),
        };
        crate::unsupported_media::unsupported_parts(&mut req.messages, &rules);
        crate::prompt::bound_images(&mut req.messages);
        Ok(Prepared {
            request: req,
            http: shaped.http,
            result: shaped.result,
        })
    }

    pub(super) fn fit_output(&self, request: LLMRequest, size: Option<(u64, u64)>) -> LLMRequest {
        fit_output(
            request,
            self.model.output_limit().max(0) as u64,
            self.model.context_limit().max(0) as u64,
            size,
        )
    }

    /// `measuredPrompt`: the prompt size, only while the model, variant and agent that were measured still match;
    /// they shape the request.
    pub(super) fn measured_prompt(&self, messages: &[Message]) -> Option<(u64, u64)> {
        let model = self.model.model_ref();
        let Message::Assistant(anchor) = messages
            .iter()
            .rev()
            .find(|m| has_measured_prompt(m, &model))?
        else {
            return None;
        };
        if anchor.model.id != model.id
            || anchor.model.variant != model.variant
            || anchor.agent != self.loaded.sel.agent.id
        {
            return None;
        }
        Some(estimate_prompt_view(&PromptView {
            messages,
            model,
            provider_metadata_key: metadata_key(self.model),
            input_modalities: &self.model.capabilities().input,
            // Unused: there is a measured response.
            system: vec![],
            tools: &[],
        }))
    }

    /// ```text
    ///   first:  [E1 … E8][E9 E10]                  →  [S1 + "E9 E10"]
    ///   again:  [S1 + "E9 E10"][E11 … E18][E19]    →  [S2 + "E19"]      S2 covers the whole current conversation
    /// ```
    ///
    /// The model is sent the whole conversation, including the tail kept beside the summary, then the summary
    /// prompt, so the summary reuses the normal request's prompt cache.
    pub(super) async fn summarize(&self, budget: i64, keep: u64) -> Result<Res, Fail> {
        let messages = self.messages();
        let Some(split) = split_conversation(messages, keep) else {
            return Err(failure("compaction.unavailable", "Nothing to compact yet"));
        };
        // A background summary covers all of its messages; what follows them is kept when it is swapped in.
        let keep_id = if self.background.is_some() {
            None
        } else {
            split.keep_id
        };
        let previous = previous_compaction(messages).and_then(previous_summary);
        let jobs = oc_config::flag::enabled(&self.loaded.sel.location.entries, "compaction_jobs");
        let prompt = build_prompt_with_jobs(
            previous.is_some(),
            previous.is_some_and(|s| s.contains(LEGACY_HEADING)),
            jobs,
        );
        let prepared = self.prepare(messages, budget).await?;
        // Size the unchanged request with the number that decided to compact: the last response's count plus an
        // estimate of what came after it. Characters overstate a conversation whose old reasoning the provider drops.
        // A hook can still make this request larger than that count; the provider then rejects it and it is resent as
        // text. An overflow already proved the count low, so it keeps the character estimate.
        let measured = if *self.trigger == Trigger::Overflow {
            None
        } else {
            self.measured_prompt(messages)
        };
        let overhead = (token_estimate(&prompt) + token_estimate(NUDGE)) as i64;
        // Automatic compaction starts past the ceiling, so the whole conversation is sent unchanged while the window
        // can still fit the summary. Below that, the history before the tail is sent instead: unchanged when it
        // fits, and as text otherwise.
        let limit = self.model.limit();
        let output = prepared
            .request
            .generation
            .as_ref()
            .and_then(|g| g.max_tokens);
        let fit = if *self.trigger == Trigger::Overflow {
            budget
        } else {
            budget.max(summary_room(limit.context, limit.input, output))
        };
        let history = without_tail(&prepared.request, keep_id.as_deref());
        let history_is_prepared = !keep_id.as_deref().is_some_and(|k| {
            prepared
                .request
                .messages
                .iter()
                .any(|m| m.id.as_deref() == Some(k))
        });
        // The provider just rejected this conversation, so sending it unchanged again would be rejected too.
        let overflow = *self.trigger == Trigger::Overflow;
        // Boxed (here and on the native path): the request attempts, each opening a stream, are a large future.
        let delivered = self.deliver(
            &prepared,
            Mode::Summary { prompt },
            budget - overhead,
            fit - overhead,
            &history,
            measured,
            history_is_prepared,
            overflow,
        );
        let mut result = Box::pin(delivered).await?;
        let Some(keep_id) = keep_id else {
            return Ok(result);
        };
        // A compaction hook may choose its own kept range.
        let mut metadata = Metadata::new();
        metadata.insert("keepID".into(), Value::String(keep_id));
        metadata.extend(result.metadata.take().unwrap_or_default());
        result.metadata = Some(metadata);
        Ok(result)
    }

    pub(super) async fn compact_natively(&self, budget: i64) -> Result<Res, Fail> {
        let messages = &self.loaded.messages;
        if !messages.iter().any(|m| !message_to_text(m).is_empty()) {
            return Err(failure("compaction.unavailable", "Nothing to compact yet"));
        }
        let prepared = self.prepare(messages, budget).await?;
        let history = prepared.request.clone();
        Box::pin(self.deliver(
            &prepared,
            Mode::Native,
            budget,
            budget,
            &history,
            None,
            true,
            false,
        ))
        .await
    }

    pub(super) fn publish(
        &self,
        outcome: Result<Res, SessionError>,
    ) -> anyhow::Result<CompactOutcome> {
        let (cost, tokens) = match *self.spent.lock() {
            Some((c, t)) => (Some(c), Some(t)),
            None => (None, None),
        };
        match outcome {
            Err(error) => {
                self.engine
                    .app
                    .bus
                    .commit_one(SessionEvent::CompactionFailed {
                        session_id: self.session_id.clone(),
                        reason: self.trigger.reason(),
                        error: error.clone(),
                        input_id: self.trigger.input_id(),
                        cost,
                        tokens,
                    })?;
                Ok(CompactOutcome::Failed(error))
            }
            Ok(mut res) => {
                // Read these when the compaction lands, not when a background summary was written.
                let mut metadata = Metadata::new();
                if oc_config::flag::enabled(&self.loaded.sel.location.entries, "compaction_jobs") {
                    let subagents =
                        collect_compaction_subagents(&self.engine.app, &self.session_id);
                    let background =
                        collect_compaction_background(&self.engine.app, &self.session_id);
                    if !subagents.is_empty() {
                        metadata.insert("subagents".into(), Value::Array(subagents));
                    }
                    if !background.is_empty() {
                        metadata.insert("background".into(), Value::Array(background));
                    }
                }
                // Upstream preserves `outcome.metadata` unchanged if both snapshot lists are empty,
                // including an explicitly present empty object. Otherwise it spreads `listed` first
                // and the result metadata last, so hook-provided fields take precedence.
                let result_metadata = res.metadata.take();
                let metadata = if metadata.is_empty() {
                    result_metadata
                } else {
                    metadata.extend(result_metadata.unwrap_or_default());
                    Some(metadata)
                };
                self.engine.app.bus.commit(vec![Durable1 {
                    event: SessionEvent::CompactionEnded {
                        session_id: self.session_id.clone(),
                        reason: self.trigger.reason(),
                        model: Some(stamped_model(
                            res.native.is_some(),
                            self.model.model_ref(),
                            self.loaded.resolved.model_ref(),
                        )),
                        native: res.native,
                        text: res.text,
                        cost,
                        tokens,
                    },
                    metadata,
                    id: None,
                }])?;
                Ok(CompactOutcome::Completed)
            }
        }
    }
}

/// A window replays only on the model it is stamped with. One a hook supplied for a summary was not written by the
/// compaction agent's model, so it belongs to the session's model (v2.4.6 compaction.ts:343-346, #68836).
fn stamped_model(
    native: bool,
    compaction: oc_schema::types::ModelRef,
    session: oc_schema::types::ModelRef,
) -> oc_schema::types::ModelRef {
    if native { session } else { compaction }
}

#[cfg(test)]
mod stamped_model_tests;
