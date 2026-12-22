//! One step attempt (`core/session/runner/step.ts`): stream the provider response, publish it,
//! run local tools concurrently, then settle the step.

mod recovery;
mod settlement;
mod stream;
mod tools;

use crate::bus::Bus;
use crate::errors::StepFailed;
use crate::retry::{Decision, Policy};
use crate::usage::Cost;
use async_trait::async_trait;
#[cfg(test)]
use futures::future::FutureExt;
use oc_ai::{AIError, Client, LLMRequest};
use oc_schema::types::{Metadata, ModelRef, SessionError, ToolContent};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use self::recovery::{Recoveries, Recovery, RetryInput, recover_or_retry};
use self::settlement::{Tail, publish_step_end, step_result};
use self::stream::{
    StreamCtx, StreamState, capture_start_snapshot, drive_provider_stream, is_handoff_interrupt,
    new_publisher,
};
pub use self::tools::COOPERATIVE_STOP;
#[cfg(test)]
use self::tools::Run;
#[cfg(test)]
use self::tools::join_tool_runs;
use self::tools::{
    ToolOutcomes, fail_declined_calls, fail_unsettled_calls, join_and_collect, start_tools,
    stop_tools,
};

pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: serde_json::Value,
}

pub enum ToolRun {
    Ok {
        content: Vec<ToolContent>,
        metadata: Option<Metadata>,
        /// The tool accepted a complete response and the active model turn should end successfully.
        terminal: bool,
    },
    Failed {
        error: SessionError,
        metadata: Option<Metadata>,
    },
    /// User declined (`Permission.DeclinedError`), question dismissed (message), or location closed.
    Declined {
        question: Option<String>,
    },
    Interrupted,
    Defect(String),
}

pub type Progress = Arc<dyn Fn(Metadata) + Send + Sync>;

/// `session.retry` hook: receives the error, attempt and proposed decision JSON, returns the decision.
pub type RetryHook = Arc<
    dyn Fn(
            SessionError,
            u32,
            serde_json::Value,
        ) -> futures::future::BoxFuture<'static, serde_json::Value>
        + Send
        + Sync,
>;

#[async_trait]
pub trait ToolRunner: Send + Sync {
    /// Runs one local call. `cancel` interrupts it (the tool drops its work); `stop` is the user's cooperative stop
    /// (`Tool.Context.cancel`), which a tool may listen for to settle its own call with what it has.
    async fn run(
        &self,
        call: ToolCall,
        progress: Progress,
        cancel: CancellationToken,
        stop: oc_tools::Stop,
    ) -> ToolRun;
}

#[async_trait]
pub trait Snapshotter: Send + Sync {
    async fn capture(&self) -> Option<String>;
    async fn files(&self, from: &str, to: &str) -> Option<Vec<String>>;
}

pub enum Outcome {
    Completed {
        needs_continuation: bool,
    },
    /// Retry the step after the decision's delay. `fresh_assistant`: output had started, so that message stays as is
    /// (history replays it cut at its last local call that ran) and the retry streams into a new one.
    Retry {
        error: SessionError,
        decision: Decision,
        fresh_assistant: bool,
    },
    RecoverFull,
    Compacted,
    /// Learned media bounds were tightened after a `media-limit` or `payload-too-large` rejection before durable
    /// output: the retry sends fewer media items (v2.4.6 `step.ts` `TrimMedia`).
    TrimMedia,
    /// The route rejected a thinking block sent back with an empty signature: requiring signatures makes the next
    /// attempt drop them.
    RequireSignature,
    /// The step finished with `length`.
    OutputLimit {
        needs_continuation: bool,
    },
    /// The step finished with `stop` without emitting any visible text or tool calls.
    EmptyResponse,
}

#[derive(Debug, thiserror::Error)]
pub enum StepError {
    #[error("interrupted")]
    Interrupted,
    /// A tool call was declined (permission/question): the drain records a
    /// deliberate user stop reason before settling as interrupted (upstream
    /// `stopReason("user")` on decline).
    #[error("declined")]
    Declined,
    #[error("{0}")]
    Failed(#[from] StepFailed),
    #[error(transparent)]
    Defect(#[from] anyhow::Error),
}

pub struct Input<'a> {
    pub bus: Bus,
    pub client: Client,
    pub session_id: String,
    pub assistant_message_id: String,
    pub agent: String,
    pub model: ModelRef,
    pub provider_metadata_key: String,
    pub cost: Vec<Cost>,
    pub request: LLMRequest,
    pub tool_choice_none: bool,
    pub tools: Arc<dyn ToolRunner>,
    pub snapshots: Option<Arc<dyn Snapshotter>>,
    pub recover_continuation: bool,
    pub retry: &'a mut Policy,
    pub cancel: CancellationToken,
    pub location_closed: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Why the execution is being interrupted, once it is (`input.interruption`): `User` when someone stopped it.
    pub interruption: Option<Arc<dyn Fn() -> Option<crate::coordinator::Reason> + Send + Sync>>,
    /// Whether this server has prepared a PTY handoff for the next server (`PersistentPty.handoffPrepared`).
    /// On a non-user interruption with no declines, we return `StepError::Interrupted` WITHOUT settling
    /// tool calls — the next server's `SessionRestart` reattaches and settles them.
    pub handoff_prepared: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// The current retry attempt index (1-based from `Policy`), for `opencode.retry.attempt` span annotation.
    pub retry_attempt: Option<u32>,
    /// `session.retry` plugin hook: `(error, attempt, decision)` → decision.
    pub retry_hook: Option<RetryHook>,
    /// `session.http.request` / `session.http.response` middleware.
    pub http_hook: Option<Arc<dyn oc_ai::route::transport::HttpHook>>,
    /// The session's Responses WebSocket (`StreamOptions.webSocket`) for WebSocket-transport models.
    pub web_socket: Option<Arc<dyn oc_ai::route::websocket::ChannelExecutor>>,
    /// Runner-owned overflow recovery (compaction); returns whether it succeeded.
    pub recover_overflow: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
    /// Tightens learned media bounds after a `media-limit` or `payload-too-large` rejection before durable output;
    /// returns whether the retry will send less (`recoverMedia`, v2.4.6).
    pub recover_media:
        Option<Box<dyn FnOnce(AIError) -> futures::future::BoxFuture<'a, bool> + Send + 'a>>,
    /// Records that the route rejects empty thinking signatures, so the retry drops unsigned thinking.
    pub recover_signature: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
    /// The request replays a thinking block with an empty signature (`ThinkingSignature.sendsEmptySignature`).
    pub sends_empty_signature: bool,
}

/// The message of a panic payload (`panic!("...")` carries a `&str` or a `String`).
pub fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(s) => *s,
        Err(payload) => match payload.downcast::<&'static str>() {
            Ok(s) => s.to_string(),
            Err(_) => "panic".to_string(),
        },
    }
}

pub async fn attempt(input: Input<'_>) -> Result<Outcome, StepError> {
    use tracing::Instrument;
    let span = tracing::info_span!(
        "SessionStep.attempt",
        "gen_ai.provider.name" = %input.model.provider_id,
        "gen_ai.request.model" = %input.model.id,
        "gen_ai.agent.name" = %input.agent,
        "opencode.retry.attempt" = input.retry_attempt,
    );
    attempt_inner(input).instrument(span).await
}

async fn attempt_inner(input: Input<'_>) -> Result<Outcome, StepError> {
    let snapshots = input.snapshots.clone();
    let start_snapshot = capture_start_snapshot(&snapshots);
    let publisher = new_publisher(&input, &start_snapshot);
    let mut state = StreamState {
        runs: Vec::new(),
        overflow: None,
        terminal_tool_accepted: false,
        step_index: 0,
    };
    let stream_cancel = input.cancel.child_token();
    let terminal_tool = CancellationToken::new();

    // ---- provider stream ----
    // The drain now waits for the provider: background work that waited for it to yield runs.
    crate::yields::reached(&input.session_id);
    let ctx = StreamCtx {
        client: &input.client,
        request: &input.request,
        http_hook: &input.http_hook,
        web_socket: &input.web_socket,
        tools: &input.tools,
        tool_choice_none: input.tool_choice_none,
    };
    let stream_result =
        drive_provider_stream(&ctx, &publisher, stream_cancel, &terminal_tool, &mut state).await;
    let _ = publisher.flush();
    let stream_interrupted = input.cancel.is_cancelled();
    let stream_failure = stream_result.err();
    let StreamState {
        mut runs,
        mut overflow,
        mut terminal_tool_accepted,
        ..
    } = state;

    if stream_interrupted && !publisher.has_started() && start_snapshot.peek().is_none() {
        return Err(StepError::Interrupted);
    }
    if overflow.is_none() && publisher.has_started() {
        publisher.streamed().await?;
    }
    let user_stop =
        || input.interruption.as_ref().and_then(|f| f()) == Some(crate::coordinator::Reason::User);
    if stream_interrupted {
        stop_tools(&mut runs, user_stop());
    }
    // The attempt now awaits the tools, which lets the executions still pending start.
    start_tools(&mut runs);

    // ---- join tools ---- (see `join_tool_runs`)
    let ToolOutcomes {
        declines,
        tools_interrupted,
        tool_defect,
    } = join_and_collect(
        &mut runs,
        &input.cancel,
        stream_interrupted,
        &input.interruption,
        &input.handoff_prepared,
        &mut terminal_tool_accepted,
    )
    .await;

    if is_handoff_interrupt(&input, stream_interrupted, tools_interrupted, &declines) {
        return Err(StepError::Interrupted);
    }

    // An interrupted stream is not a provider failure: upstream's stream exit is an interruption, not an
    // `AIError`, so the aborted request (`Request aborted`) must not be retried or reported
    // (session/runner/step.ts `llmFailure = streamFailure instanceof AIError ? ...`).
    let recoveries = Recoveries {
        overflow: input.recover_overflow,
        media: input.recover_media,
        signature: input.recover_signature,
    };
    let (llm_error, retry, recorded) = match recover_or_retry(
        RetryInput {
            session_id: &input.session_id,
            model: &input.model,
            sends_empty_signature: input.sends_empty_signature,
            recover_continuation: input.recover_continuation,
            retry: &mut *input.retry,
            retry_hook: &input.retry_hook,
        },
        recoveries,
        &publisher,
        &mut overflow,
        &stream_failure,
        stream_interrupted,
    )
    .await?
    {
        Recovery::Done(outcome) => return Ok(outcome),
        Recovery::Failed {
            llm_error,
            retry,
            recorded,
        } => (llm_error, retry, recorded),
    };
    if let Some(e) = &llm_error {
        publisher.fail_assistant(e.clone()).await?;
    }
    fail_declined_calls(&publisher, &input.location_closed, &declines)?;
    let interrupted = !declines.is_empty() || stream_interrupted || tools_interrupted;
    fail_unsettled_calls(
        &publisher,
        &recorded,
        &llm_error,
        stream_failure.is_none(),
        interrupted,
        &tool_defect,
    )
    .await?;

    let record = publisher.record();
    if record.finish.is_some() || record.failure.is_some() {
        publish_step_end(
            &input.bus,
            &input.session_id,
            &input.cost,
            &snapshots,
            &start_snapshot,
            &publisher,
            &record,
        )
        .await?;
    }

    step_result(Tail {
        llm_error: &llm_error,
        retry,
        declines: &declines,
        tools_interrupted,
        stream_failure,
        stream_interrupted,
        tool_defect,
        location_closed: &input.location_closed,
        record,
        terminal_tool_accepted,
        tool_choice_none: input.tool_choice_none,
    })
}

#[cfg(test)]
mod tests;
