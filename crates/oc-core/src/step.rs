//! One step attempt (`core/session/runner/step.ts`): stream the provider response, publish it,
//! run local tools concurrently, then settle the step.

use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::FutureExt;
use tokio_util::sync::CancellationToken;

use oc_ai::error::FailureClassification;
use oc_ai::{AIError, Client, ErrorKind, LLMEvent, LLMRequest};
use oc_schema::event::SessionEvent;
use oc_schema::types::{FinishReason, Metadata, ModelRef, SessionError, ToolContent};

use crate::bus::Bus;
use crate::errors::{StepFailed, from_ai};
use crate::publisher::{Input as PubInput, Publisher, StepRecord};
use crate::retry::{Decision, Policy};
use crate::usage::{Cost, calculate_cost};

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

fn aborted(m: &str) -> SessionError {
    SessionError::new("aborted", m)
}

fn is_interrupted_stream(e: &AIError) -> bool {
    e.is_interrupted_stream()
}

fn recovery_full(e: &AIError) -> bool {
    matches!(&*e.kind, ErrorKind::Transport { recovery: Some(r), .. } if r == "retry-full" || r == "rotate-and-retry-full")
}

fn overflow_event(e: &LLMEvent) -> bool {
    matches!(e, LLMEvent::ProviderError { classification: Some(c), .. } if c == "context-overflow")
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

struct Run {
    /// The execution, until it is started (`start_tools`).
    task: Option<futures::future::BoxFuture<'static, ToolRun>>,
    handle: Option<tokio::task::JoinHandle<ToolRun>>,
    id: String,
    /// Interrupts the execution.
    cancel: CancellationToken,
    /// The call's cooperative stop (`makeCancel`).
    stop: oc_tools::Stop,
}

/// How long a user's stop waits for the tools it asked to stop before interrupting them (`COOPERATIVE_STOP`).
pub const COOPERATIVE_STOP: std::time::Duration = std::time::Duration::from_secs(5);

/// `stopTools`: a user's stop asks each tool awaiting its stop to settle its own call and interrupts every other
/// tool; any other interruption interrupts them all. Executions not started yet never run. Returns whether every
/// call was interrupted at once (nothing to wait for cooperatively).
fn stop_tools(runs: &mut [Run], user: bool) -> bool {
    let mut cooperative = false;
    for r in runs.iter_mut() {
        if r.task.take().is_some() {
            // Not started: an interrupted fiber that has not started never runs.
            r.cancel.cancel();
            continue;
        }
        if user && r.stop.trigger() {
            cooperative = true;
        } else {
            r.cancel.cancel();
        }
    }
    !cooperative
}

/// Starts the tool executions forked so far, in call order.
///
/// Upstream forks each execution with `Effect.forkScoped`, which does not run the fiber at once: Effect 4.0.1
/// schedules it as a macrotask (`forkUnsafe` → `scheduleTask` → `setImmediate`), so it starts only when the
/// provider fiber yields to the event loop: when it waits for provider bytes that have not arrived, or after the
/// stream ended, `Step.Streamed` was published and the attempt awaits the tools. Tool calls already received are
/// all published (`tool.called`) before any of them runs, and a call that settles without I/O (an unknown tool)
/// still settles after `step.streamed` when the response ends in the same read.
fn start_tools(runs: &mut [Run]) {
    for r in runs.iter_mut() {
        if let Some(task) = r.task.take() {
            // The forked fiber keeps the drain's trace.
            r.handle = Some(tokio::spawn(oc_util::trace::inherit(task)));
        }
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

type StartSnapshot = futures::future::Shared<futures::future::BoxFuture<'static, Option<String>>>;

/// What the provider-stream drain mutates and the rest of the attempt reads.
struct StreamState {
    runs: Vec<Run>,
    overflow: Option<LLMEvent>,
    terminal_tool_accepted: bool,
    step_index: u32,
}

/// The `Input` fields the provider-stream drain reads (borrowed field by field, as `Input` is not `Sync`).
struct StreamCtx<'a> {
    client: &'a Client,
    request: &'a LLMRequest,
    http_hook: &'a Option<Arc<dyn oc_ai::route::transport::HttpHook>>,
    web_socket: &'a Option<Arc<dyn oc_ai::route::websocket::ChannelExecutor>>,
    tools: &'a Arc<dyn ToolRunner>,
    tool_choice_none: bool,
}

/// The recovery callbacks moved out of `Input`.
struct Recoveries<'a> {
    overflow: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
    media: Option<Box<dyn FnOnce(AIError) -> futures::future::BoxFuture<'a, bool> + Send + 'a>>,
    signature: Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>,
}

/// Tool calls that ended the step abnormally.
struct ToolOutcomes {
    declines: Vec<(String, Option<String>)>,
    tools_interrupted: bool,
    tool_defect: Option<String>,
}

/// What the end of `attempt_inner` needs to pick the step's result.
struct Tail<'a> {
    llm_error: &'a Option<SessionError>,
    retry: Option<Decision>,
    declines: &'a [(String, Option<String>)],
    tools_interrupted: bool,
    stream_failure: Option<AIError>,
    stream_interrupted: bool,
    tool_defect: Option<String>,
    location_closed: &'a Arc<dyn Fn() -> bool + Send + Sync>,
    record: StepRecord,
    terminal_tool_accepted: bool,
    tool_choice_none: bool,
}

async fn attempt_inner(mut input: Input<'_>) -> Result<Outcome, StepError> {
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

/// What `recover_or_retry` decided: a finished outcome, or the failure state the step continues with.
enum Recovery {
    Done(Outcome),
    Failed {
        llm_error: Option<SessionError>,
        retry: Option<Decision>,
        recorded: StepRecord,
    },
}

/// The parts of `Input` that `recover_or_retry` reads, borrowed field by field (the one-shot recovery closures are
/// moved out of `Input` separately).
struct RetryInput<'x> {
    session_id: &'x str,
    model: &'x ModelRef,
    sends_empty_signature: bool,
    recover_continuation: bool,
    retry: &'x mut Policy,
    retry_hook: &'x Option<RetryHook>,
}

/// Runs the recoveries and the retry decision that happen before any failure is written to the session.
async fn recover_or_retry(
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

fn new_publisher(input: &Input<'_>, start_snapshot: &StartSnapshot) -> Arc<Publisher> {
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
fn capture_start_snapshot(snapshots: &Option<Arc<dyn Snapshotter>>) -> StartSnapshot {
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
fn is_handoff_interrupt(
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
fn llm_failure_of(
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
async fn drive_provider_stream(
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

/// Builds the (not yet started) execution of one local tool call.
fn fork_tool_run(
    ctx: &StreamCtx<'_>,
    publisher: &Arc<Publisher>,
    terminal_tool: &CancellationToken,
    id: &str,
    name: &str,
    args: &serde_json::Value,
) -> Run {
    // Interrupting the step does not interrupt its tools by itself: `stop_tools` decides, per call.
    let cancel = CancellationToken::new();
    let stop = oc_tools::Stop::new();
    let call = ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        input: args.clone(),
    };
    let p = publisher.clone();
    let call_id = id.to_string();
    let progress: Progress = Arc::new(move |m| {
        let _ = p.progress(&call_id, m);
    });
    let tools = ctx.tools.clone();
    let c = cancel.clone();
    let st = stop.clone();
    let none = ctx.tool_choice_none;
    let p = publisher.clone();
    let terminal_tool = terminal_tool.clone();
    // Each tool publishes its terminal event as soon as it settles, concurrently with the stream.
    let task = async move {
        let run = if none {
            ToolRun::Failed {
                error: SessionError::new(
                    "tool.execution",
                    "Tools are disabled after the maximum agent steps",
                ),
                metadata: None,
            }
        } else {
            tools
                .run(
                    ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        input: call.input,
                    },
                    progress,
                    c,
                    st,
                )
                .await
        };
        publish_tool_result(&p, &call.id, &call.name, run, &terminal_tool)
    }
    .boxed();
    Run {
        task: Some(task),
        handle: None,
        id: id.to_string(),
        cancel,
        stop,
    }
}

/// Publishes a settled call's terminal event; the returned run carries only what the join needs.
fn publish_tool_result(
    p: &Arc<Publisher>,
    call_id: &str,
    call_name: &str,
    run: ToolRun,
    terminal_tool: &CancellationToken,
) -> ToolRun {
    match run {
        ToolRun::Ok {
            content,
            metadata,
            terminal,
        } => match p.tool_execution(call_id, call_name, content, metadata) {
            Ok(()) => {
                if terminal {
                    terminal_tool.cancel();
                }
                ToolRun::Ok {
                    content: vec![],
                    metadata: None,
                    terminal,
                }
            }
            Err(e) => ToolRun::Defect(e.to_string()),
        },
        ToolRun::Failed { error, metadata } => match p.fail_tool(call_id, error, metadata) {
            Ok(_) => ToolRun::Ok {
                content: vec![],
                metadata: None,
                terminal: false,
            },
            Err(e) => ToolRun::Defect(e.to_string()),
        },
        other => other,
    }
}

/// Joins the tool runs (see `join_tool_runs`) and sorts their results.
async fn join_and_collect(
    runs: &mut Vec<Run>,
    cancel: &CancellationToken,
    stream_interrupted: bool,
    interruption: &Option<Arc<dyn Fn() -> Option<crate::coordinator::Reason> + Send + Sync>>,
    handoff_prepared: &Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    terminal_tool_accepted: &mut bool,
) -> ToolOutcomes {
    let user_stop =
        || interruption.as_ref().and_then(|f| f()) == Some(crate::coordinator::Reason::User);
    let handing_off = || handoff_prepared.as_ref().is_some_and(|f| f());
    let join = join_tool_runs(runs, cancel, stream_interrupted, &user_stop, &handing_off).await;
    collect_tool_outcomes(
        runs,
        join.results,
        join.interrupted_while_waiting,
        terminal_tool_accepted,
    )
}

/// Sorts the joined tool results into declines, interruption and the first defect.
fn collect_tool_outcomes(
    runs: &mut Vec<Run>,
    results: Vec<ToolRun>,
    interrupted_while_waiting: bool,
    terminal_tool_accepted: &mut bool,
) -> ToolOutcomes {
    let mut declines: Vec<(String, Option<String>)> = Vec::new();
    let mut tools_interrupted = interrupted_while_waiting;
    let mut tool_defect: Option<String> = None;
    for (r, result) in runs.drain(..).zip(results) {
        match result {
            ToolRun::Ok { terminal, .. } => *terminal_tool_accepted |= terminal,
            ToolRun::Failed { .. } => {}
            ToolRun::Declined { question } => declines.push((r.id, question)),
            ToolRun::Interrupted => tools_interrupted = true,
            ToolRun::Defect(m) => {
                tool_defect.get_or_insert(m);
            }
        }
    }
    ToolOutcomes {
        declines,
        tools_interrupted,
        tool_defect,
    }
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

/// Fails each declined call with the user's answer, or the shutdown notice when the location closed.
fn fail_declined_calls(
    publisher: &Arc<Publisher>,
    location_closed: &Arc<dyn Fn() -> bool + Send + Sync>,
    declines: &[(String, Option<String>)],
) -> anyhow::Result<()> {
    for (id, question) in declines {
        let message = if location_closed() {
            "Interaction cancelled because the location shut down".to_string()
        } else {
            question
                .clone()
                .unwrap_or_else(|| "The user declined this tool call".into())
        };
        publisher.fail_tool(id, aborted(&message), None)?;
    }
    Ok(())
}

/// Settles the calls and assistant message the step left open (interruption, defect, missing results).
async fn fail_unsettled_calls(
    publisher: &Arc<Publisher>,
    recorded: &StepRecord,
    llm_error: &Option<SessionError>,
    stream_ok: bool,
    interrupted: bool,
    tool_defect: &Option<String>,
) -> anyhow::Result<()> {
    let tool_failure = if interrupted {
        Some(aborted("Tool execution interrupted"))
    } else if let Some(d) = tool_defect {
        Some(SessionError::new("unknown", d.clone()))
    } else if recorded.provider_failed {
        Some(aborted("Tool execution interrupted"))
    } else {
        None
    };
    if let Some(f) = &tool_failure {
        publisher.fail_unsettled_tools(f, "all")?;
    }
    if interrupted {
        publisher
            .fail_assistant(aborted("Step interrupted"))
            .await?;
    }
    if llm_error.is_some() || (stream_ok && !recorded.provider_failed) {
        let missing = SessionError::new(
            "tool.result-missing",
            "Provider did not return a tool result",
        );
        let any = publisher.fail_unsettled_tools(&missing, "hosted")?;
        if any && llm_error.is_none() && recorded.finish.is_none() {
            publisher.fail_assistant(missing).await?;
        }
        publisher.fail_incomplete_tools()?;
    }
    Ok(())
}

/// Captures the end snapshot and commits `step.ended`, or the step failure when the step failed.
async fn publish_step_end(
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
fn step_result(t: Tail<'_>) -> Result<Outcome, StepError> {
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
    Ok(Outcome::Completed { needs_continuation })
}

/// What the join section decided (extracted from `attempt_inner`).
struct JoinOutcome {
    results: Vec<ToolRun>,
    interrupted_while_waiting: bool,
}

/// Await every call, but watch for the first failure (upstream step.ts:206-227):
/// waiting for every tool hides a decline/defect behind a sibling that keeps
/// running, so the first Declined/Defect stops the rest (`stopTools`) instead of
/// waiting for them. Ordinary failures settle inside their own call and never
/// trip the watcher. During a handoff an interrupt-only sibling exit is not a
/// failure and must not stop its siblings mid-save.
/// Interrupted while waiting, the step stops its tools and still reads each exit
/// once all have ended, so what they raised while stopping counts; a user's stop
/// waits up to `COOPERATIVE_STOP` for the calls it asked to stop first.
///
/// The join section of `attempt_inner`, extracted so the production stop/grace semantics
/// are directly testable: await every call, but the first Declined/Defect (or a
/// non-handoff Interrupted) stops the siblings via `stop_tools`; a user stop gives
/// listening tools `COOPERATIVE_STOP` to settle before interrupting the rest.
async fn join_tool_runs(
    runs: &mut [Run],
    cancel: &CancellationToken,
    stream_interrupted: bool,
    user_stop: &(dyn Fn() -> bool + Send + Sync),
    handing_off: &(dyn Fn() -> bool + Send + Sync),
) -> JoinOutcome {
    let mut interrupted_while_waiting = false;
    let results: Vec<ToolRun> = {
        let tokens: Vec<CancellationToken> = runs.iter().map(|r| r.cancel.clone()).collect();
        let interrupt_all = || tokens.iter().for_each(CancellationToken::cancel);
        let mut watch: futures::stream::FuturesUnordered<
            futures::future::BoxFuture<'static, (usize, ToolRun)>,
        > = futures::stream::FuturesUnordered::new();
        for (index, r) in runs.iter_mut().enumerate() {
            let handle = r.handle.take();
            watch.push(
                async move {
                    // A tool that panics is a defect of that call (upstream: a tool fiber
                    // that dies), not an interruption of the step.
                    let run = match handle {
                        None => ToolRun::Interrupted,
                        Some(handle) => match handle.await {
                            Ok(run) => run,
                            Err(e) if e.is_panic() => {
                                ToolRun::Defect(panic_message(e.into_panic()))
                            }
                            Err(_) => ToolRun::Interrupted,
                        },
                    };
                    (index, run)
                }
                .boxed(),
            );
        }
        let mut slots: Vec<Option<ToolRun>> = Vec::new();
        slots.resize_with(runs.len(), || None);
        let mut finished = 0usize;
        let mut cooperative =
            !runs.is_empty() && stream_interrupted && !runs.iter().all(|r| r.cancel.is_cancelled());
        let mut stopped_for_failure = false;
        'join: while finished < runs.len() {
            if stream_interrupted {
                break 'join;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    interrupted_while_waiting = true;
                    break 'join;
                }
                next = watch.next() => {
                    let Some((index, run)) = next else { break 'join };
                    finished += 1;
                    let trips = matches!(run, ToolRun::Declined { .. } | ToolRun::Defect(_))
                        || (!handing_off() && matches!(run, ToolRun::Interrupted));
                    slots[index] = Some(run);
                    if trips && finished < runs.len() && !stopped_for_failure {
                        stopped_for_failure = true;
                        cooperative = !stop_tools(runs, user_stop());
                        if cooperative {
                            // User stop: give listening tools the grace window, then
                            // interrupt whatever has not settled (upstream stopTools).
                            match tokio::time::timeout(COOPERATIVE_STOP, async {
                                while let Some((i, r)) = watch.next().await {
                                    slots[i] = Some(r);
                                }
                            })
                            .await
                            {
                                Ok(()) => {}
                                Err(_) => interrupt_all(),
                            }
                            break 'join;
                        }
                        interrupt_all();
                    }
                }
            }
        }
        if finished < runs.len() || stopped_for_failure {
            if !stream_interrupted && !stopped_for_failure {
                interrupted_while_waiting = true;
                cooperative = !stop_tools(runs, user_stop());
            }
            if cooperative {
                match tokio::time::timeout(COOPERATIVE_STOP, async {
                    while let Some((i, r)) = watch.next().await {
                        slots[i] = Some(r);
                    }
                })
                .await
                {
                    Ok(()) => {}
                    Err(_) => {
                        interrupt_all();
                        while let Some((i, r)) = watch.next().await {
                            slots[i] = Some(r);
                        }
                    }
                }
            } else {
                while let Some((i, r)) = watch.next().await {
                    slots[i] = Some(r);
                }
            }
        }
        slots
            .into_iter()
            .map(|slot| slot.unwrap_or(ToolRun::Interrupted))
            .collect()
    };
    JoinOutcome {
        results,
        interrupted_while_waiting,
    }
}

#[cfg(test)]
mod tests;
