//! The `Engine` entry points: compaction checks, compaction, and background precompute.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use oc_ai::catalog::ResolvedModel;
use oc_ai::types::Message as LlmMessage;
use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::message::CompactionReason;
use oc_schema::types::{Metadata, ModelRef, SessionError};
use parking_lot::Mutex;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{
    CACHE_MARGIN, CompactOutcome, Interrupted, PRECOMPUTE_LEAD, PRECOMPUTE_MAX_FAILURES,
    SHRINK_STEPS, Settings, Trigger, UNKNOWN_WINDOW,
};
use crate::compaction::estimate::{
    calculate_ceiling, estimate_message, has_measured_prompt, is_completed_compaction,
    oldest_to_drop,
};
use crate::compaction::flatten::estimate_prompt;
use crate::compaction::run::{
    AbortOnDrop, Background, Fail, Precomputed, Res, Run, cache_lifetime, held_index,
    prompt_tokens, tail_limit, tail_tokens,
};
use crate::runner::{Engine, Loaded};
use crate::session::history::is_native_compaction;

impl Engine {
    /// `estimatePrompt(context)` with the snapshot's tool definitions (before request hooks, see
    /// `estimate_tools`): `(measured, estimated)`.
    pub fn estimate_prompt(&self, loaded: &Loaded) -> (u64, u64) {
        estimate_prompt(loaded, &self.estimate_tools(loaded))
    }

    /// `estimateContext = measured + estimated`
    pub fn estimate_context(&self, loaded: &Loaded) -> u64 {
        let (m, e) = self.estimate_prompt(loaded);
        m + e
    }

    /// `due(context, ceiling)`: false right after a completed compaction, or while the latest measured
    /// response predates the latest native checkpoint; else whether the context estimate reaches the ceiling.
    pub fn compaction_due(&self, loaded: &Loaded, ceiling: Option<i64>) -> bool {
        self.compaction_due_with(loaded, ceiling, None)
    }

    /// [`Engine::compaction_due`] with the context's estimate when it is already known.
    pub fn compaction_due_with(
        &self,
        loaded: &Loaded,
        ceiling: Option<i64>,
        estimate: Option<(u64, u64)>,
    ) -> bool {
        let messages = &loaded.messages;
        if messages.last().is_some_and(is_completed_compaction) {
            return false;
        }
        let model = loaded.resolved.model_ref();
        let measured = messages
            .iter()
            .rposition(|m| has_measured_prompt(m, &model))
            .map(|i| i as i64)
            .unwrap_or(-1);
        let checkpoint = messages
            .iter()
            .rposition(is_native_compaction)
            .map(|i| i as i64)
            .unwrap_or(-1);
        if measured < checkpoint {
            return false;
        }
        match ceiling {
            None => false,
            Some(c) => {
                estimate
                    .map(|(m, e)| m + e)
                    .unwrap_or_else(|| self.estimate_context(loaded)) as i64
                    >= c
            }
        }
    }

    pub(super) async fn compaction_model(&self, loaded: &Loaded) -> Option<ResolvedModel> {
        let agent = loaded.sel.agents.items.get("compaction")?;
        let m = agent.model.as_ref()?;
        let catalog = self
            .models
            .catalog_at(&loaded.sel.location.entries, Some(&loaded.sel.location.key))
            .await
            .ok()?;
        catalog.model(&m.provider_id, &m.id)?;
        self.models
            .resolve_selected(
                Some(&loaded.sel.location.key),
                &catalog,
                &loaded.sel.session.id,
                m,
                crate::plugin_request::Kind::Compaction,
                &agent.id,
            )
            .await
            .ok()
    }

    /// `SessionCompaction.compact(trigger)`: one span, the parent of every request the compaction sends (the summary,
    /// its reminder, the shorter resends).
    pub async fn compact(
        self: &Arc<Self>,
        loaded: &Loaded,
        trigger: Trigger,
        cancel: CancellationToken,
    ) -> anyhow::Result<CompactOutcome> {
        // Boxed: the summary request's future is large, and the turn's step awaits a compaction before every call.
        oc_util::trace::span(Box::pin(self.compact_in_span(loaded, trigger, cancel))).await
    }

    pub(super) async fn compact_in_span(
        self: &Arc<Self>,
        loaded: &Loaded,
        trigger: Trigger,
        cancel: CancellationToken,
    ) -> anyhow::Result<CompactOutcome> {
        let settings = Settings::from_entries(&loaded.sel.location.entries);
        let session_model = &loaded.resolved;
        // Only the user compacts when automatic compaction is off, overflow included.
        if !matches!(trigger, Trigger::Manual { .. }) && !settings.auto {
            return Ok(CompactOutcome::Skipped);
        }
        if trigger == Trigger::Auto {
            let limit = session_model.limit();
            if !self.compaction_due(
                loaded,
                calculate_ceiling(limit.context, limit.input, settings.buffer.as_ref()),
            ) {
                return Ok(CompactOutcome::Skipped);
            }
        }
        let held = self.precomputed.lock().remove(&loaded.sel.session.id);
        let native = session_model.compaction.as_deref() == Some("native");
        let agent_model = if native {
            None
        } else {
            self.compaction_model(loaded).await
        };
        let model = agent_model.as_ref().unwrap_or(session_model);
        let limit = model.limit();
        // An unknown window never triggers auto compaction, but the compaction request still needs a size to aim for.
        let cap = calculate_ceiling(limit.context, limit.input, settings.buffer.as_ref())
            .or_else(|| calculate_ceiling(UNKNOWN_WINDOW, limit.input, settings.buffer.as_ref()))
            .unwrap_or(i64::MAX);
        // The provider just rejected this context, so the estimate ran low; the first attempt already aims below it.
        let budget = if trigger == Trigger::Overflow {
            cap.min((self.estimate_context(loaded) as f64 * SHRINK_STEPS[0]).floor() as i64)
        } else {
            cap
        };

        let run = Run {
            engine: self,
            loaded,
            model,
            trigger: &trigger,
            session_id: loaded.sel.session.id.clone(),
            cancel: cancel.clone(),
            spent: Mutex::new(None),
            background: None,
            keep: settings.keep,
        };
        // The runner opened the manual compaction's message when it delivered the `/compact` item. An automatic
        // one opens here, before any wait.
        if !matches!(trigger, Trigger::Manual { .. }) {
            self.app.bus.commit_one(SessionEvent::CompactionStarted {
                session_id: run.session_id.clone(),
                reason: CompactionReason::Auto,
                input_id: None,
            })?;
        }
        let work = async {
            // A summary still being written shows as a running compaction while it is waited for.
            if let Some(held) = held
                && let Some(res) = use_precomputed(&run, held, budget, native).await
            {
                return Ok(res);
            }
            if native {
                run.compact_natively(budget).await
            } else {
                run.summarize(budget, settings.keep).await
            }
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            r = work => Some(r),
        };
        let Some(result) = result else {
            // A manual compaction settles through its `/compact` inbox item, which the runner owns.
            if !matches!(trigger, Trigger::Manual { .. }) {
                run.publish(Err(SessionError::new(
                    "compaction.interrupted",
                    "Compaction was interrupted",
                )))?;
            }
            return Err(Interrupted.into());
        };
        match result {
            Ok(res) => run.publish(Ok(res)),
            Err(Fail::Failure(error)) => run.publish(Err(error)),
            Err(Fail::Ai(cause)) => run.publish(Err(crate::errors::from_ai(&cause))),
            Err(Fail::Defect(e)) => Err(e),
        }
    }
}

/// `usePrecomputed`: the held summary plus everything since it, kept verbatim, when it still describes this
/// conversation and that tail is short. Waits for a summary still being written. `None`, after stopping the
/// background work, when it cannot be used; compaction then summarizes as usual. A summary is plain text, so it
/// serves any model (and an overflow compaction too), but a session that switched to native compaction compacts
/// natively.
pub(super) async fn use_precomputed(
    run: &Run<'_>,
    held: Precomputed,
    budget: i64,
    native: bool,
) -> Option<Res> {
    let messages = &run.loaded.messages;
    let index = held_index(&held, messages);
    let usable = !native && index.is_some_and(|i| tail_tokens(messages, i) <= tail_limit(budget));
    let Precomputed {
        keep_id,
        usage,
        task,
        ..
    } = held;
    let mut task = AbortOnDrop(task);
    if !usable {
        return None;
    }
    let mut res = match (&mut task.0).await {
        Ok(Ok(res)) => res,
        _ => return None,
    };
    // Background calls were billed as they finished; the compaction's message still shows what it cost.
    for (cost, tokens) in usage.lock().iter() {
        run.add_spent(*cost, tokens);
    }
    let mut metadata = Metadata::new();
    metadata.insert("keepID".into(), Value::String(keep_id));
    metadata.extend(res.metadata.take().unwrap_or_default());
    res.metadata = Some(metadata);
    Some(res)
}

impl Engine {
    /// `precompute`: once the context is within `PRECOMPUTE_LEAD` of the ceiling (at most half the room the cycle
    /// started with), and the latest response's prompt cache still has `CACHE_MARGIN` to live, summarizes everything
    /// before that response in the background. That is the prefix the provider just processed, so the summary request
    /// reads it from the prompt cache. The summary is held, not applied: swapping it in now would rewrite the prefix
    /// and throw away the cache for every step until compaction is actually due. One summary is held per session
    /// until compaction takes it, or until it fails or falls too far behind, when a newer response replaces it.
    /// `fresh`: load the session's latest history into the context first (the step before going idle).
    pub async fn precompute(self: &Arc<Self>, loaded: &Loaded, fresh: bool) -> anyhow::Result<()> {
        let settings = Settings::from_entries(&loaded.sel.location.entries);
        if !settings.background || !settings.auto {
            return Ok(());
        }
        let reloaded;
        let loaded = if fresh {
            let messages = crate::session::history::load(
                &self.app.db,
                &loaded.sel.session.id,
                crate::session::history::Boundary::Latest,
            )?;
            reloaded = Loaded {
                messages,
                ..loaded.clone()
            };
            &reloaded
        } else {
            loaded
        };
        if loaded.resolved.compaction.as_deref() == Some("native") {
            return Ok(());
        }
        let limit = loaded.resolved.limit();
        // An unknown window has an infinite ceiling, which this never reaches. Past the ceiling it still starts: at
        // the end of a turn, the next prompt then swaps it in instead of waiting for a summary.
        let Some(ceiling) = calculate_ceiling(limit.context, limit.input, settings.buffer.as_ref())
        else {
            return Ok(());
        };
        let estimate = self.estimate_prompt(loaded);
        let model_ref = loaded.resolved.model_ref();
        let messages = &loaded.messages;
        // On a small window the lead is at most half the room the cycle started with, so the summary still covers
        // more than the previous one.
        let cycle_start = match messages.iter().find(|m| has_measured_prompt(m, &model_ref)) {
            Some(Message::Assistant(first)) => {
                first.tokens.as_ref().map(prompt_tokens).unwrap_or(0)
            }
            _ => 0,
        };
        let lead = PRECOMPUTE_LEAD.min((ceiling as f64 - cycle_start as f64) / 2.0);
        if ((estimate.0 + estimate.1) as f64) < ceiling as f64 - lead {
            return Ok(());
        }
        let Some(anchor_index) = messages
            .iter()
            .rposition(|m| has_measured_prompt(m, &model_ref))
            .filter(|i| *i > 0)
        else {
            return Ok(());
        };
        let Message::Assistant(anchor) = &messages[anchor_index] else {
            return Ok(());
        };
        if anchor.tokens.is_none() {
            return Ok(());
        }
        let session_id = loaded.sel.session.id.clone();
        let existing = self.precomputed.lock().remove(&session_id);
        let failed = existing
            .as_ref()
            .is_some_and(|e| e.state.load(Ordering::SeqCst) == 2);
        let failures = existing.as_ref().map(|e| e.failures).unwrap_or(0) + failed as u32;
        if let Some(existing) = existing {
            let index = held_index(&existing, messages);
            let keep = match index {
                Some(i) if !failed && tail_tokens(messages, i) <= existing.tail_limit => true,
                // Summarizing up to the same response again would repeat the same request.
                Some(_) => existing.keep_id == anchor.id || failures >= PRECOMPUTE_MAX_FAILURES,
                None => false,
            };
            if keep {
                self.precomputed.lock().insert(session_id, existing);
                return Ok(());
            }
            existing.cancel();
        }
        // After a model switch nothing is cached for the new model yet; wait until its first response has written it.
        if anchor.model.id != model_ref.id || anchor.model.variant != model_ref.variant {
            return Ok(());
        }
        // The same once the latest response is older than the cache lifetime, as when the user comes back from a
        // break: the summary would write the whole prefix again, at the same time as the next request.
        let age = oc_schema::id::now_ms() as i64 - anchor.time.created as i64;
        if age > cache_lifetime(loaded.resolved.cache_ttl()) - CACHE_MARGIN {
            return Ok(());
        }
        let model = self
            .compaction_model(loaded)
            .await
            .unwrap_or_else(|| loaded.resolved.clone());
        let model_limit = model.limit();
        let cap = calculate_ceiling(
            model_limit.context,
            model_limit.input,
            settings.buffer.as_ref(),
        )
        .or_else(|| calculate_ceiling(UNKNOWN_WINDOW, model_limit.input, settings.buffer.as_ref()))
        .unwrap_or(i64::MAX);
        let usage = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(AtomicU8::new(0));
        let background = Background {
            messages: messages[..anchor_index].to_vec(),
            usage: usage.clone(),
        };
        let (engine, context, keep, done) =
            (self.clone(), loaded.clone(), settings.keep, state.clone());
        // Forked inside the `SessionCompaction.precompute` span: the drain's trace, and that span is the parent of the
        // summary's requests.
        let task = tokio::spawn(oc_util::trace::inherit(oc_util::trace::span(async move {
            let trigger = Trigger::Auto;
            let run = Run {
                engine: &engine,
                loaded: &context,
                model: &model,
                trigger: &trigger,
                session_id: context.sel.session.id.clone(),
                cancel: CancellationToken::new(),
                spent: Mutex::new(None),
                background: Some(background),
                keep,
            };
            let result = run.summarize(cap, keep).await;
            if let Err(Fail::Defect(error)) = &result {
                tracing::warn!(%error, "background compaction failed");
            }
            done.store(if result.is_ok() { 1 } else { 2 }, Ordering::SeqCst);
            result
        })));
        self.precomputed.lock().insert(
            session_id,
            Precomputed {
                first_id: messages.first().map(|m| m.id().to_string()),
                keep_id: anchor.id.clone(),
                tail_limit: tail_limit(cap),
                failures,
                usage,
                state,
                task,
            },
        );
        Ok(())
    }

    /// Whether a background summary held for `session_id` is still being written (for tests that need it settled).
    #[doc(hidden)]
    pub fn precompute_running(&self, session_id: &str) -> bool {
        self.precomputed
            .lock()
            .get(session_id)
            .is_some_and(|held| held.state.load(Ordering::SeqCst) == 0)
    }

    /// Stops the background summaries of the sessions `matches` selects (their location closed).
    pub fn cancel_precomputed(&self, matches: impl Fn(&str) -> bool) {
        self.precomputed.lock().retain(|session, held| {
            if matches(session) {
                held.cancel();
                false
            } else {
                true
            }
        });
    }
}

/// `recentUserMessages`: the newest whole, real user messages within `keep` tokens (no skills, no synthetic
/// guidance), lowered for the model. Used by native trigger-mechanism compaction.
pub fn recent_user_messages(
    messages: &[Message],
    model: &ModelRef,
    input_modalities: &[String],
    keep: u64,
) -> Vec<LlmMessage> {
    let users: Vec<Message> = messages
        .iter()
        .filter_map(|m| match m {
            Message::User { .. } => {
                let mut m = m.clone();
                if let Message::User { skills, .. } = &mut m {
                    *skills = None;
                }
                Some(m)
            }
            _ => None,
        })
        .collect();
    let mut sendable = crate::lower::to_llm_messages(&users, model, None);
    crate::prompt::unsupported_parts(&mut sendable, input_modalities, "");
    crate::prompt::bound_images(&mut sendable);
    let start = oldest_to_drop(&sendable, estimate_message, keep as i64);
    sendable.split_off(start)
}
