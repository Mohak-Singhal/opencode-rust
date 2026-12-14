//! Provider stream drain: publishing LLM events, classifying stream failures and handoff interrupts.

use super::tools::{Run, fork_tool_run, start_tools};
use super::{Input, Snapshotter, ToolCall, ToolRunner};
use crate::publisher::{Input as PubInput, Publisher, StepRecord};
use futures::StreamExt;
use futures::future::FutureExt;
use oc_ai::{AIError, Client, ErrorKind, LLMEvent, LLMRequest};
use oc_schema::types::{FinishReason, SessionError};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) fn aborted(m: &str) -> SessionError {
    SessionError::new("aborted", m)
}

pub(super) fn is_interrupted_stream(e: &AIError) -> bool {
    e.is_interrupted_stream()
}

pub(super) fn recovery_full(e: &AIError) -> bool {
    matches!(&*e.kind, ErrorKind::Transport { recovery: Some(r), .. } if r == "retry-full" || r == "rotate-and-retry-full")
}

fn overflow_event(e: &LLMEvent) -> bool {
    matches!(e, LLMEvent::ProviderError { classification: Some(c), .. } if c == "context-overflow")
}

pub(super) type StartSnapshot =
    futures::future::Shared<futures::future::BoxFuture<'static, Option<String>>>;

/// What the provider-stream drain mutates and the rest of the attempt reads.
pub(super) struct StreamState {
    pub(super) runs: Vec<Run>,
    pub(super) overflow: Option<LLMEvent>,
    pub(super) terminal_tool_accepted: bool,
    pub(super) step_index: u32,
}

/// The `Input` fields the provider-stream drain reads (borrowed field by field, as `Input` is not `Sync`).
pub(super) struct StreamCtx<'a> {
    pub(super) client: &'a Client,
    pub(super) request: &'a LLMRequest,
    pub(super) http_hook: &'a Option<Arc<dyn oc_ai::route::transport::HttpHook>>,
    pub(super) web_socket: &'a Option<Arc<dyn oc_ai::route::websocket::ChannelExecutor>>,
    pub(super) tools: &'a Arc<dyn ToolRunner>,
    pub(super) tool_choice_none: bool,
}

pub(super) fn new_publisher(input: &Input<'_>, start_snapshot: &StartSnapshot) -> Arc<Publisher> {
    Publisher::new(
        input.bus.clone(),
        PubInput {
            session_id: input.session_id.clone(),
            agent: input.agent.clone(),
            model: input.model.clone(),
            provider_metadata_key: input.provider_metadata_key.clone(),
            started: oc_schema::id::now_ms(),
            assistant_message_id: input.assistant_message_id.clone(),
            pending_snapshot: Some(start_snapshot.clone().boxed()),
        },
    )
}

/// Starts the start-snapshot capture once; every user of the shared future gets the same result.
pub(super) fn capture_start_snapshot(snapshots: &Option<Arc<dyn Snapshotter>>) -> StartSnapshot {
    let s = snapshots.clone();
    async move {
        match s {
            Some(s) => s.capture().await,
            None => None,
        }
    }
    .boxed()
    .shared()
}

/// Whether the interrupt is a PTY handoff, which leaves the step unsettled for the next server.
pub(super) fn is_handoff_interrupt(
    input: &Input<'_>,
    stream_interrupted: bool,
    tools_interrupted: bool,
    declines: &[(String, Option<String>)],
) -> bool {
    // AE-22: PTY handoff bypass.
    // A server handing its process daemon over leaves the step as a crash would: unsettled calls and no
    // step end. The next server settles them when the Session resumes and takes over the shell commands
    // still running for them. Any other interrupt settles the calls here.
    // Upstream (step.ts lines 190-196):
    //   if ((streamInterrupted || tools.interrupted) && tools.declines.length === 0
    //       && input.interruption?.() !== "user" && input.handoffPrepared?.() === true)
    //     return yield* Effect.interrupt
    (stream_interrupted || tools_interrupted)
        && declines.is_empty()
        && input
            .interruption
            .as_ref()
            .is_none_or(|f| f() != Some(crate::coordinator::Reason::User))
        && input.handoff_prepared.as_ref().is_some_and(|f| f())
}

/// The failure the step reports: the provider's, or `incomplete-stream` when the response ended with an unknown
/// finish reason.
pub(super) fn llm_failure_of(
    provider_failure: &Option<AIError>,
    stream_failure: &Option<AIError>,
    recorded: &StepRecord,
) -> Option<AIError> {
    let unknown_finish = stream_failure.is_none()
        && recorded
            .finish
            .as_ref()
            .is_some_and(|f| f.finish == FinishReason::Unknown);
    provider_failure.clone().or_else(|| {
        unknown_finish.then(|| {
            AIError::new(
                ErrorKind::InvalidProviderOutput {
                    classification: Some("incomplete-stream".into()),
                    route: None,
                },
                "The provider response ended with an unknown finish reason.",
            )
        })
    })
}

/// Streams the provider response into the publisher and forks a tool execution per local call.
pub(super) async fn drive_provider_stream(
    ctx: &StreamCtx<'_>,
    publisher: &Arc<Publisher>,
    stream_cancel: CancellationToken,
    terminal_tool: &CancellationToken,
    state: &mut StreamState,
) -> Result<(), AIError> {
    let options = oc_ai::StreamOptions {
        http: ctx.http_hook.clone(),
        web_socket: ctx.web_socket.clone(),
    };
    let mut stream = ctx
        .client
        .stream_opts(ctx.request.clone(), stream_cancel, options)
        .await?;
    loop {
        // Events of a read that already arrived are handled without yielding; only a wait for more provider
        // output lets the forked tool executions start (see `start_tools`).
        let next = match stream.next().now_or_never() {
            Some(next) => {
                if terminal_tool.is_cancelled() {
                    state.terminal_tool_accepted = true;
                    break;
                }
                next
            }
            None => {
                start_tools(&mut state.runs);
                tokio::select! {
                    biased;
                    _ = terminal_tool.cancelled() => {
                        state.terminal_tool_accepted = true;
                        break;
                    }
                    next = stream.next() => next,
                }
            }
        };
        let Some(item) = next else { break };
        let event = item?;
        if let LLMEvent::StepStart { index } = &event {
            state.step_index = *index;
        }
        if state.overflow.is_some() || publisher.has_provider_error() {
            continue;
        }
        if overflow_event(&event) && !publisher.record().output_started {
            state.overflow = Some(event);
            continue;
        }
        publisher
            .publish(&event)
            .await
            .map_err(|e| AIError::new(ErrorKind::UnknownProvider, e.to_string()))?;
        if let LLMEvent::ToolCall {
            id,
            name,
            input: args,
            provider_executed,
            ..
        } = &event
        {
            if *provider_executed == Some(true) {
                continue;
            }
            let run = fork_tool_run(ctx, publisher, terminal_tool, id, name, args);
            state.runs.push(run);
        }
    }
    if state.terminal_tool_accepted {
        publish_terminal_finish(publisher, state.step_index).await?;
    }
    Ok(())
}

/// Publishes the `Stop` step finish that ends a model turn a terminal tool accepted.
async fn publish_terminal_finish(
    publisher: &Arc<Publisher>,
    step_index: u32,
) -> Result<(), AIError> {
    let reason = oc_ai::types::FinishReasonDetails::new(FinishReason::Stop);
    publisher
        .publish(&LLMEvent::StepFinish {
            index: step_index,
            reason: reason.clone(),
            usage: None,
            provider_metadata: None,
        })
        .await
        .map_err(|e| AIError::new(ErrorKind::UnknownProvider, e.to_string()))?;
    publisher
        .publish(&LLMEvent::Finish {
            reason,
            usage: None,
            provider_metadata: None,
        })
        .await
        .map_err(|e| AIError::new(ErrorKind::UnknownProvider, e.to_string()))?;
    Ok(())
}
