//! Recovery/settlement half of `run_step`: retry hooks, overflow and
//! signature recovery, and outcome settlement (extracted from
//! `runner/turn.rs`; behavior-neutral relocation).

use std::sync::Arc;

use oc_schema::event::SessionEvent;
use oc_schema::types::SessionError;
use tokio_util::sync::CancellationToken;

use super::super::{CONTINUE_AFTER_EMPTY_RESPONSE, CONTINUE_AFTER_OUTPUT_LIMIT, Engine, Loaded};
use super::{Recover, StepState};
use crate::coordinator::DrainError;
use crate::step;
use crate::step::{Outcome, StepError};

impl Engine {
    /// `webSocket: "session"` + `model.transport === "websocket"` (model-request.ts): the session's socket
    /// carries the step when the route offers one; HTTP hooks still wrap any HTTP fallback.
    pub(super) fn session_web_socket(
        &self,
        loaded: &Loaded,
        session_id: &str,
    ) -> Option<Arc<dyn oc_ai::route::websocket::ChannelExecutor>> {
        let key = &loaded.sel.location.key;
        (loaded.resolved.transport.as_deref() == Some("websocket")).then(|| {
            let interceptor = crate::plugin_request::ws_hooks(
                &self.app.plugins,
                key,
                crate::plugin_request::Kind::Primary,
                session_id,
                &loaded.sel.agent.id,
                &loaded.resolved.model_ref(),
            );
            let idle = crate::model_transport::IdleTimeout::from_chunk_timeout(
                loaded.resolved.chunk_timeout,
            );
            self.app.model_transport.bind(session_id, interceptor, idle)
        })
    }

    /// The `session.retry` plugin hook, when a plugin has one for the model's provider.
    pub(super) fn retry_hook(&self, loaded: &Loaded, session_id: &str) -> Option<step::RetryHook> {
        let key = loaded.sel.location.key.clone();
        crate::plugin_request::has_retry_hook(
            &self.app.plugins,
            &key,
            &loaded.resolved.model.provider_id,
        )
        .then(|| {
            let plugins = self.app.plugins.clone();
            let (session, agent, model) = (
                session_id.to_string(),
                loaded.sel.agent.id.clone(),
                loaded.resolved.model_ref(),
            );
            let hook: step::RetryHook = Arc::new(move |error, attempt, decision| {
                let (plugins, key, session, agent, model) = (
                    plugins.clone(),
                    key.clone(),
                    session.clone(),
                    agent.clone(),
                    model.clone(),
                );
                Box::pin(async move {
                    crate::plugin_request::retry(
                        &plugins, &key, &session, &agent, &model, &error, attempt, decision,
                    )
                    .await
                })
            });
            hook
        })
    }

    /// Compacts after a context-overflow rejection; resolves to whether it completed.
    pub(super) fn overflow_recovery<'a>(
        self: &Arc<Self>,
        loaded: &'a Loaded,
        cancel: &CancellationToken,
        enabled: bool,
    ) -> Recover<'a> {
        let this = self.clone();
        let cancel = cancel.clone();
        Box::new(move || {
            Box::pin(async move {
                enabled
                    && matches!(
                        this.compact(loaded, crate::compaction::Trigger::Overflow, cancel)
                            .await,
                        Ok(crate::compaction::CompactOutcome::Completed)
                    )
            })
        })
    }

    /// Records that the route rejects empty thinking signatures, so the retry drops unsigned thinking.
    pub(super) fn signature_recovery<'a>(
        &self,
        failed: oc_ai::LLMRequest,
        enabled: bool,
    ) -> Recover<'a> {
        let signatures = self.signatures.clone();
        Box::new(move || {
            Box::pin(async move {
                if !enabled {
                    return false;
                }
                signatures.reject(&failed);
                true
            })
        })
    }

    /// Acts on one attempt's outcome. `Some(continues)` ends the step; `None` runs another attempt.
    pub(super) async fn settle_outcome(
        self: &Arc<Self>,
        loaded: &Loaded,
        session_id: &str,
        outcome: Result<Outcome, StepError>,
        st: &mut StepState,
        cancel: &CancellationToken,
    ) -> Result<Option<bool>, DrainError> {
        match outcome {
            Ok(Outcome::Completed { needs_continuation }) => {
                // The session is about to go idle, which leaves the background summary time to finish.
                if !needs_continuation {
                    self.precompute(loaded, true)
                        .await
                        .map_err(DrainError::Failed)?;
                }
                return Ok(Some(needs_continuation));
            }
            Ok(Outcome::Retry {
                error,
                decision,
                fresh_assistant,
            }) => {
                crate::retry::wait(
                    &self.app.bus,
                    session_id,
                    &st.assistant,
                    decision,
                    error,
                    cancel,
                )
                .await?;
                // A failure after output started keeps that message; the retry streams into a new one and history
                // replays the failed one cut at its last local call that ran (no continuation prompt since 2.3.0).
                if fresh_assistant {
                    st.assistant = oc_schema::id::message();
                }
                st.retry_attempt = Some(decision.attempt);
            }
            Ok(Outcome::OutputLimit { needs_continuation }) => {
                // The current response is included. User input or any other finish breaks the streak.
                if self
                    .output_limit_exhausted(session_id)
                    .map_err(DrainError::Failed)?
                {
                    return Err(DrainError::Failed(
                        crate::errors::StepFailed(SessionError::new(
                            "output-limit",
                            "Response still truncated after two output token limit continuations",
                        ))
                        .into(),
                    ));
                }
                if needs_continuation {
                    return Ok(Some(true));
                }
                self.app.bus.commit_one(SessionEvent::Synthetic {
                    session_id: session_id.to_string(),
                    text: CONTINUE_AFTER_OUTPUT_LIMIT.into(),
                    description: None,
                    metadata: None,
                })?;
                st.assistant = oc_schema::id::message();
                st.retry_attempt = None;
            }
            Ok(Outcome::EmptyResponse) => {
                if self
                    .empty_response_exhausted(session_id)
                    .map_err(DrainError::Failed)?
                {
                    return Err(DrainError::Failed(
                        crate::errors::StepFailed(SessionError::new(
                            "empty-response",
                            "Response remained empty after two continuations",
                        ))
                        .into(),
                    ));
                }
                self.app.bus.commit_one(SessionEvent::Synthetic {
                    session_id: session_id.to_string(),
                    text: CONTINUE_AFTER_EMPTY_RESPONSE.into(),
                    description: None,
                    metadata: None,
                })?;
                st.assistant = oc_schema::id::message();
                st.retry_attempt = None;
            }
            Ok(Outcome::Compacted) => {
                st.recover_overflow = false;
                crate::media_limit::MEDIA_LIMITS.clear_session(session_id);
                st.assistant = oc_schema::id::message();
                st.retry_attempt = None;
            }
            Ok(Outcome::TrimMedia) => {
                st.media_recoveries = st.media_recoveries.saturating_sub(1);
                st.retry_attempt = None;
            }
            Ok(Outcome::RecoverFull) => {
                st.recover_continuation = false;
                st.retry_attempt = None;
            }
            Ok(Outcome::RequireSignature) => {
                // The route now requires signatures, so the next attempt drops the unsigned thinking it refused.
                st.recover_signature = false;
                st.retry_attempt = None;
            }
            Err(StepError::Interrupted) => return Err(DrainError::Interrupted),
            Err(StepError::Declined) => {
                // Upstream records `stopReason("user")` when a decline ends
                // the drain, so settlement is a user interruption (idle
                // append), not a shutdown.
                self.app
                    .coordinator()
                    .record_stop_reason(session_id, crate::coordinator::Reason::User);
                return Err(DrainError::Interrupted);
            }
            Err(StepError::Failed(f)) => return Err(DrainError::Failed(f.into())),
            Err(StepError::Defect(e)) => return Err(DrainError::Failed(e)),
        }
        Ok(None)
    }
}
