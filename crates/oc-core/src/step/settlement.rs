//! Step settlement: writing the step end and choosing the step result.

use super::stream::StartSnapshot;
use super::{Outcome, Snapshotter, StepError};
use crate::bus::Bus;
use crate::errors::StepFailed;
use crate::publisher::{Publisher, StepRecord};
use crate::retry::Decision;
use crate::usage::{Cost, calculate_cost};
use oc_ai::AIError;
use oc_schema::event::SessionEvent;
use oc_schema::types::SessionError;
use std::sync::Arc;

/// What the end of `attempt_inner` needs to pick the step's result.
pub(super) struct Tail<'a> {
    pub(super) llm_error: &'a Option<SessionError>,
    pub(super) retry: Option<Decision>,
    pub(super) declines: &'a [(String, Option<String>)],
    pub(super) tools_interrupted: bool,
    pub(super) stream_failure: Option<AIError>,
    pub(super) stream_interrupted: bool,
    pub(super) tool_defect: Option<String>,
    pub(super) location_closed: &'a Arc<dyn Fn() -> bool + Send + Sync>,
    pub(super) record: StepRecord,
    pub(super) terminal_tool_accepted: bool,
    pub(super) tool_choice_none: bool,
}

/// Captures the end snapshot and commits `step.ended`, or the step failure when the step failed.
pub(super) async fn publish_step_end(
    bus: &Bus,
    session_id: &str,
    cost: &[Cost],
    snapshots: &Option<Arc<dyn Snapshotter>>,
    start_snapshot: &StartSnapshot,
    publisher: &Arc<Publisher>,
    record: &StepRecord,
) -> Result<(), StepError> {
    let start = start_snapshot.clone().await;
    let end = match snapshots {
        Some(s) => s.capture().await,
        None => None,
    };
    let files = match (&start, &end, snapshots) {
        (Some(a), Some(b), _) if a == b => Some(vec![]),
        (Some(a), Some(b), Some(s)) => s.files(a, b).await,
        _ => None,
    };
    // What an endpoint says it charged beats the catalog; a reported zero is authoritative.
    let usage = record.finish.as_ref().map(|f| {
        (
            f.cost.unwrap_or_else(|| calculate_cost(cost, &f.tokens)),
            f.tokens,
        )
    });
    if record.failure.is_some() {
        publisher
            .publish_step_failure(
                usage.map(|u| u.0),
                usage.map(|u| u.1),
                end.clone(),
                files.clone(),
            )
            .await?;
    } else if let (Some(f), Some((cost, tokens))) = (&record.finish, usage) {
        let aid = publisher.start_assistant().await?;
        bus.commit_one(SessionEvent::StepEnded {
            session_id: session_id.to_string(),
            assistant_message_id: aid,
            finish: f.finish,
            raw_finish: f.raw_finish.clone(),
            native: f.native.clone(),
            cost,
            tokens,
            snapshot: end,
            files,
        })?;
    }
    Ok(())
}

/// The step's result once everything is settled, in upstream's order of precedence.
pub(super) fn step_result(t: Tail<'_>) -> Result<Outcome, StepError> {
    if let (Some(error), Some(decision)) = (t.llm_error, t.retry)
        && t.declines.is_empty()
        && !t.tools_interrupted
    {
        return Ok(Outcome::Retry {
            error: error.clone(),
            decision,
            fresh_assistant: true,
        });
    }
    if let Some(f) = t.stream_failure {
        if t.stream_interrupted {
            return Err(StepError::Interrupted);
        }
        return Err(StepError::Defect(f.into()));
    }
    if !t.declines.is_empty() {
        if (t.location_closed)() {
            return Ok(Outcome::Completed {
                needs_continuation: true,
            });
        }
        return Err(StepError::Declined);
    }
    // Upstream re-raises a tool defect only when the step also interrupted a tool
    // (`if (tools.interrupted && tools.failure) return yield* Effect.failCause(tools.failure)`,
    // v2.4.6 step.ts:418). A defect that interrupted nothing has already failed its own call
    // with `toSessionError(defect)` above, and the step settles normally (step.ts:419-424).
    if t.tools_interrupted {
        if let Some(d) = t.tool_defect {
            return Err(StepError::Defect(anyhow::anyhow!(d)));
        }
        return Err(StepError::Interrupted);
    }
    if let Some(f) = t.record.failure {
        return Err(StepError::Failed(StepFailed(f)));
    }
    if t.stream_interrupted {
        return Err(StepError::Interrupted);
    }
    let needs_continuation =
        !t.terminal_tool_accepted && !t.tool_choice_none && t.record.needs_continuation;
    if t.record
        .finish
        .as_ref()
        .is_some_and(|f| f.finish == oc_schema::types::FinishReason::Length)
    {
        return Ok(Outcome::OutputLimit { needs_continuation });
    }
    if !needs_continuation
        && !t.terminal_tool_accepted
        && !t.record.has_visible_output
        && t.record
            .finish
            .as_ref()
            .is_some_and(|f| f.finish == oc_schema::types::FinishReason::Stop)
    {
        return Ok(Outcome::EmptyResponse);
    }
    Ok(Outcome::Completed { needs_continuation })
}
