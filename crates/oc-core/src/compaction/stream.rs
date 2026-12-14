//! Streaming the summary request and delivering its result.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use oc_ai::error::FailureClassification;
use oc_ai::route::transport::HttpHook;
use oc_ai::types::{ContentPart, Message as LlmMessage};
use oc_ai::{AIError, ErrorKind, LLMEvent, LLMRequest};
use oc_schema::types::{FinishReason, Metadata, SessionError};
use serde_json::json;

use super::{NUDGE, SHRINK_STEPS, filled};
use crate::compaction::engine::recent_user_messages;
use crate::compaction::estimate::{estimate_llm_request, token_estimate};
use crate::compaction::flatten::{costs, flatten_and_drop_oldest};
use crate::compaction::run::{Fail, Mode, Prepared, Res, Run, Streamed, failure};

impl Run<'_> {
    pub(super) async fn stream(
        &self,
        request: LLMRequest,
        http: Option<Arc<dyn HttpHook>>,
    ) -> Result<Streamed, Fail> {
        let costs = costs(self.model);
        let mut streamed = Streamed {
            text: String::new(),
        };
        let mut stream = self
            .engine
            .client
            .stream_with(request, self.cancel.clone(), http)
            .await
            .map_err(Fail::Ai)?;
        while let Some(event) = stream.next().await {
            match event.map_err(Fail::Ai)? {
                LLMEvent::ProviderError {
                    message,
                    classification,
                    ..
                } => {
                    let classification = match classification.as_deref() {
                        None => return Err(failure("provider.error", &message)),
                        Some("context-overflow") => Some(FailureClassification::ContextOverflow),
                        Some("payload-too-large") => Some(FailureClassification::PayloadTooLarge),
                        Some("media-limit") => Some(FailureClassification::MediaLimit),
                        Some(_) => None,
                    };
                    return Err(Fail::Ai(AIError::new(
                        ErrorKind::InvalidRequest {
                            parameter: None,
                            classification,
                        },
                        message,
                    )));
                }
                LLMEvent::TextDelta { text, .. } if self.background.is_some() => {
                    streamed.text.push_str(&text)
                }
                LLMEvent::TextDelta { text, .. } => {
                    self.engine.app.bus.publish_session_ephemeral(
                        &self.session_id,
                        "session.compaction.delta",
                        json!({"sessionID": self.session_id, "text": text}),
                    );
                    streamed.text.push_str(&text);
                }
                LLMEvent::StepFinish { usage, .. } => {
                    let (cost, tokens) = crate::usage::record(usage.as_ref(), &costs);
                    self.spend(cost, tokens)?;
                }
                LLMEvent::Finish { reason, .. } => match reason.normalized {
                    FinishReason::Unknown => {
                        return Err(Fail::Ai(AIError::new(
                            ErrorKind::InvalidProviderOutput {
                                classification: Some("incomplete-stream".into()),
                                route: None,
                            },
                            "The provider response ended with an unknown finish reason.",
                        )));
                    }
                    FinishReason::Error => {
                        return Err(Fail::Ai(AIError::unknown_provider(
                            "Compaction generation failed",
                        )));
                    }
                    FinishReason::Length => {
                        return Err(failure(
                            "compaction.failed",
                            "Compaction summary reached the output token limit",
                        ));
                    }
                    FinishReason::ContentFilter => {
                        return Err(Fail::Failure(crate::publisher::content_filter_error(
                            "Compaction summary was blocked by the provider",
                            reason.category.as_deref(),
                            reason.explanation.as_deref(),
                        )));
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        Ok(streamed)
    }

    pub(super) async fn send(
        &self,
        mode: &Mode,
        prepared: &Prepared,
        request: LLMRequest,
        size: Option<(u64, u64)>,
    ) -> Result<Res, Fail> {
        match mode {
            Mode::Native => {
                let (replacement, usage) =
                    if request.model.route.protocol.id() == "openai-responses" {
                        let (checkpoint, usage) = self
                            .engine
                            .client
                            .compact_trigger(request, self.cancel.clone(), prepared.http.clone())
                            .await
                            .map_err(Fail::Ai)?;
                        let mut retained = recent_user_messages(
                            &self.loaded.messages,
                            &self.model.model_ref(),
                            &self.model.capabilities().input,
                            self.keep,
                        );
                        retained.push(LlmMessage::assistant(vec![ContentPart::Compaction(
                            checkpoint,
                        )]));
                        (retained, usage)
                    } else {
                        let response = self
                            .engine
                            .client
                            .compact_native(request, self.cancel.clone(), prepared.http.clone())
                            .await
                            .map_err(Fail::Ai)?;
                        (response.replacement, response.usage)
                    };
                if let Some(usage) = usage.as_ref() {
                    let (cost, tokens) = crate::usage::record(Some(usage), &costs(self.model));
                    self.spend(cost, tokens)?;
                }
                let mut native = Metadata::new();
                native.insert(
                    "messages".into(),
                    serde_json::to_value(&replacement).map_err(|e| {
                        Fail::Failure(SessionError::new("compaction.failed", e.to_string()))
                    })?,
                );
                Ok(Res {
                    text: String::new(),
                    native: Some(native),
                    metadata: None,
                })
            }
            Mode::Summary { prompt } => {
                // Hooks saw the request without the summary prompt, so it is appended here. A reply that ignores
                // the template gets one reminder before it counts as a failure.
                let mut prompted = request;
                prompted
                    .messages
                    .push(LlmMessage::user_text(prompt.clone()));
                let prompted =
                    self.fit_output(prompted, size.map(|(m, e)| (m, e + token_estimate(prompt))));
                let reply = self.stream(prompted.clone(), prepared.http.clone()).await?;
                if filled(&reply.text) {
                    return Ok(Res {
                        text: reply.text,
                        native: None,
                        metadata: None,
                    });
                }
                let mut nudged = prompted;
                nudged.messages.push(LlmMessage::user_text(NUDGE));
                let nudged = self.fit_output(
                    nudged,
                    size.map(|(m, e)| (m, e + token_estimate(prompt) + token_estimate(NUDGE))),
                );
                let retry = self.stream(nudged, prepared.http.clone()).await?;
                if filled(&retry.text) {
                    return Ok(Res {
                        text: retry.text,
                        native: None,
                        metadata: None,
                    });
                }
                Err(failure(
                    "compaction.failed",
                    if retry.text.trim().is_empty() {
                        "Compaction produced no summary"
                    } else {
                        "Compaction summary did not match the required template"
                    },
                ))
            }
        }
    }

    /// Sends the request as-is if it is estimated to fit `fit`, else `history` as-is if it fits `target`, and
    /// otherwise `history` as text aimed at `target` (see [`flatten_and_drop_oldest`]). Until the provider
    /// rejects something as too long, a request that cannot be made to fit is sent whole. A "too long" rejection
    /// means the estimate ran low, so the next attempts aim at 85%, 70%, 50%, then 35% of the first rejected
    /// request's estimate, each shortening the transcript again from scratch, and a rejection after those gives
    /// up. A "payload too large" rejection of an unchanged request resends it as text without counting; one on
    /// text counts as "too long". Other provider errors resend under the session's retry policy. `measured`, when
    /// given, sizes the unchanged request until the provider rejects it; after that it is only sent as text.
    /// `history_is_prepared`: `history` is the prepared request itself (no tail to leave out).
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn deliver(
        &self,
        prepared: &Prepared,
        mode: Mode,
        mut target: i64,
        fit: i64,
        history: &LLMRequest,
        measured_size: Option<(u64, u64)>,
        history_is_prepared: bool,
        text: bool,
    ) -> Result<Res, Fail> {
        if let Some(text) = &prepared.result {
            return Ok(Res {
                text: text.clone(),
                native: None,
                metadata: None,
            });
        }
        let messages = &self.loaded.messages;
        let model_ref = self.model.model_ref();
        let mut policy = crate::retry::Policy::default();
        let mut rejections = 0usize;
        let mut rejected: Option<u64> = None;
        let mut as_text = text;
        let mut fit = fit;
        loop {
            let measured = if rejections == 0 { measured_size } else { None };
            // `(request, is the prepared request, is `history`)`
            let unchanged = if as_text {
                None
            } else if measured
                .map(|(m, e)| m + e)
                .unwrap_or_else(|| estimate_llm_request(&prepared.request))
                as i64
                <= fit
            {
                Some((prepared.request.clone(), true, history_is_prepared))
            } else if estimate_llm_request(history) as i64 <= target {
                Some((history.clone(), history_is_prepared, true))
            } else {
                None
            };
            let (request, unchanged, is_prepared, is_history) = match unchanged {
                Some((r, p, h)) => (Some(r), true, p, h),
                None => {
                    match flatten_and_drop_oldest(history, messages, &model_ref, Some(target)) {
                        Some(r) => (Some(r), false, false, false),
                        None if rejections > 0 => (None, false, false, false),
                        None if as_text => (
                            flatten_and_drop_oldest(history, messages, &model_ref, None),
                            false,
                            false,
                            false,
                        ),
                        None => (Some(history.clone()), true, history_is_prepared, true),
                    }
                }
            };
            let Some(request) = request else {
                return Err(failure(
                    "compaction.failed",
                    "The compaction request cannot be reduced further without losing the latest exchange or checkpoint",
                ));
            };
            let estimate = estimate_llm_request(&request);
            let size = if is_prepared { measured } else { None };
            let cause = match self.send(&mode, prepared, request, size).await {
                Ok(r) => return Ok(r),
                Err(Fail::Ai(cause)) => cause,
                Err(other) => return Err(other),
            };
            let error = crate::errors::from_ai(&cause);
            let too_large = cause.classification() == Some(FailureClassification::PayloadTooLarge);
            // v2.4.6 compaction.ts:713-716: a media-count rejection of the unchanged request also retries as text.
            let media_limit = cause.classification() == Some(FailureClassification::MediaLimit);
            if (too_large || media_limit) && unchanged {
                as_text = true;
                continue;
            }
            if too_large || cause.is_context_overflow() {
                let Some(step) = SHRINK_STEPS.get(rejections) else {
                    return Err(Fail::Failure(error));
                };
                let first = *rejected.get_or_insert(size.map(|(m, e)| m + e).unwrap_or(estimate));
                // The characters can still say a rejected request fits, so the conversation or the history before
                // the tail only goes out again as text.
                if size.is_some() || is_history {
                    as_text = true;
                }
                target = (first as f64 * step).floor() as i64;
                fit = target;
                rejections += 1;
                continue;
            }
            let Some(decision) = policy.decide(&cause, cause.is_retryable()) else {
                return Err(Fail::Failure(error));
            };
            tokio::time::sleep(Duration::from_millis(decision.delay)).await;
        }
    }
}
