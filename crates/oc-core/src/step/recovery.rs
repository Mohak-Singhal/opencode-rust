//! Recoveries and the retry decision taken before a failure is written to the session.

use super::stream::{is_interrupted_stream, llm_failure_of, recovery_full};
use super::{Outcome, RetryHook, StepError};
use crate::errors::from_ai;
use crate::publisher::{Publisher, StepRecord};
use crate::retry::{Decision, Policy};
use oc_ai::error::FailureClassification;
use oc_ai::{AIError, LLMEvent};
use oc_schema::types::{ModelRef, SessionError};
use std::sync::Arc;

/// The recovery callbacks moved out of `Input`.
pub(super) struct Recoveries<'a> {
    pub(super) overflow: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
    pub(super) media:
        Option<Box<dyn FnOnce(AIError) -> futures::future::BoxFuture<'a, bool> + Send + 'a>>,
    pub(super) signature: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
}

/// What `recover_or_retry` decided: a finished outcome, or the failure state the step continues with.
// reason: a short-lived return value, matched once by the caller; boxing a variant would only add an allocation.
#[allow(clippy::large_enum_variant)]
pub(super) enum Recovery {
    Done(Outcome),
    Failed {
        llm_error: Option<SessionError>,
        retry: Option<Decision>,
        recorded: StepRecord,
    },
}

/// The parts of `Input` that `recover_or_retry` reads, borrowed field by field (the one-shot recovery closures are
/// moved out of `Input` separately).
pub(super) struct RetryInput<'x> {
    pub(super) session_id: &'x str,
    pub(super) model: &'x ModelRef,
    pub(super) sends_empty_signature: bool,
    pub(super) recover_continuation: bool,
    pub(super) retry: &'x mut Policy,
    pub(super) retry_hook: &'x Option<RetryHook>,
}

/// Runs the recoveries and the retry decision that happen before any failure is written to the session.
pub(super) async fn recover_or_retry(
    input: RetryInput<'_>,
    recoveries: Recoveries<'_>,
    publisher: &Arc<Publisher>,
    overflow: &mut Option<LLMEvent>,
    stream_failure: &Option<AIError>,
    stream_interrupted: bool,
) -> Result<Recovery, StepError> {
    let provider_failure = if stream_interrupted {
        None
    } else {
        stream_failure.clone()
    };

    if let Some(outcome) = recover_before_output(
        input.session_id,
        input.model,
        input.sends_empty_signature,
        publisher,
        provider_failure.as_ref(),
        overflow,
        recoveries,
    )
    .await?
    {
        return Ok(Recovery::Done(outcome));
    }
    let recorded = publisher.record();
    let llm_failure = llm_failure_of(&provider_failure, stream_failure, &recorded);
    let llm_error = llm_failure
        .as_ref()
        .filter(|_| !recorded.provider_failed)
        .map(from_ai);
    if input.recover_continuation
        && llm_failure.as_ref().is_some_and(recovery_full)
        && !recorded.output_started
    {
        return Ok(Recovery::Done(Outcome::RecoverFull));
    }
    let retry = decide_retry(
        input.retry,
        input.retry_hook,
        &llm_failure,
        &llm_error,
        &recorded,
    )
    .await;
    if let (Some(error), Some(decision)) = (&llm_error, retry)
        && !recorded.output_started
    {
        publisher.start_assistant().await?;
        return Ok(Recovery::Done(Outcome::Retry {
            error: error.clone(),
            decision,
            fresh_assistant: false,
        }));
    }
    Ok(Recovery::Failed {
        llm_error,
        retry,
        recorded,
    })
}

/// Media, overflow and thinking-signature recovery, each only before any output started. Returns the outcome
/// that asks the runner to retry the step differently.
async fn recover_before_output(
    session_id: &str,
    model: &ModelRef,
    sends_empty_signature: bool,
    publisher: &Arc<Publisher>,
    provider_failure: Option<&AIError>,
    overflow: &mut Option<LLMEvent>,
    recoveries: Recoveries<'_>,
) -> Result<Option<Outcome>, StepError> {
    // ---- media recovery (v2.4.6 step.ts:243-257) ----
    let media_failure = provider_failure.filter(|f| {
        matches!(
            f.classification(),
            Some(FailureClassification::MediaLimit | FailureClassification::PayloadTooLarge)
        )
    });
    if !publisher.record().output_started
        && let (Some(failure), Some(recover)) = (media_failure, recoveries.media)
        && recover(failure.clone()).await
    {
        tracing::warn!(
            sessionID = %session_id,
            kind = failure.classification().map(|c| c.as_str()).unwrap_or_default(),
            message = %failure.message,
            "provider rejected request media; trimming older media and retrying"
        );
        return Ok(Some(Outcome::TrimMedia));
    }

    // ---- overflow recovery ----
    let overflow_failure = overflow.is_some()
        || provider_failure.is_some_and(|f| {
            f.is_context_overflow()
                || f.classification() == Some(FailureClassification::PayloadTooLarge)
        });
    if !publisher.record().output_started && overflow_failure && (recoveries.overflow)().await {
        tracing::warn!(sessionID = %session_id, "provider rejected the request as too long; compacting");
        return Ok(Some(Outcome::Compacted));
    }
    if let Some(ev) = overflow.take() {
        publisher.publish(&ev).await?;
    }
    // ---- thinking signature recovery ----
    if !publisher.record().output_started
        && provider_failure
            .is_some_and(|f| f.classification() == Some(FailureClassification::InvalidReasoning))
        && sends_empty_signature
        && (recoveries.signature)().await
    {
        tracing::warn!(
            sessionID = %session_id,
            provider = %model.provider_id,
            model = %model.id,
            "provider rejected thinking with an empty signature; requiring signatures"
        );
        return Ok(Some(Outcome::RequireSignature));
    }
    Ok(None)
}

/// Decides whether the failed step retries, after the policy and the `session.retry` plugin hook.
async fn decide_retry(
    policy: &mut Policy,
    retry_hook: &Option<RetryHook>,
    llm_failure: &Option<AIError>,
    llm_error: &Option<SessionError>,
    recorded: &StepRecord,
) -> Option<Decision> {
    match (llm_failure, llm_error) {
        // Overflow, body-size and media-count rejections recover by compaction or trimming, never by a retry
        // (v2.4.6 step.ts:331-337).
        (Some(f), Some(_))
            if !f.is_context_overflow()
                && !matches!(
                    f.classification(),
                    Some(
                        FailureClassification::PayloadTooLarge | FailureClassification::MediaLimit
                    )
                ) =>
        {
            let retryable =
                f.is_retryable() || (recorded.output_started && is_interrupted_stream(f));
            match (policy.decide_raw(f, retryable), retry_hook, llm_error) {
                (None, _, _) => None,
                (Some((d, ok)), None, _) => ok.then_some(d),
                (Some((d, ok)), Some(hook), Some(error)) => {
                    let proposed = if ok {
                        serde_json::json!({ "retry": true, "delay": d.delay })
                    } else {
                        serde_json::json!({ "retry": false })
                    };
                    let decided = hook(error.clone(), d.attempt, proposed).await;
                    if decided.get("retry").and_then(serde_json::Value::as_bool) == Some(true) {
                        let delay = decided
                            .get("delay")
                            .and_then(serde_json::Value::as_f64)
                            .filter(|v| v.is_finite() && *v >= 0.0)
                            .map(|v| v.ceil() as u64)
                            .unwrap_or(d.delay);
                        Some(Decision {
                            attempt: d.attempt,
                            delay,
                        })
                    } else {
                        None
                    }
                }
                (Some((d, ok)), Some(_), None) => ok.then_some(d),
            }
        }
        _ => None,
    }
}
