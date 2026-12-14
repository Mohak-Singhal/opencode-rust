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
use crate::publisher::{Input as PubInput, Publisher};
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

async fn attempt_inner(input: Input<'_>) -> Result<Outcome, StepError> {
    let snapshots = input.snapshots.clone();
    let start_snapshot = {
        let s = snapshots.clone();
        async move {
            match s {
                Some(s) => s.capture().await,
                None => None,
            }
        }
        .boxed()
        .shared()
    };
    // Upstream forks the start-snapshot capture so it overlaps the provider request
    // (session/runner/step.ts `pendingStartSnapshot`); drive it now, not only when the step starts. An
    // interruption before any provider output then still records the step when the capture finished
    // (always, without snapshots): `step.started` + `step.failed` "Step interrupted".
    let _snapshot_driver = tokio::spawn(start_snapshot.clone());
    let publisher = Publisher::new(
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
    );
    let mut runs: Vec<Run> = Vec::new();
    let mut overflow: Option<LLMEvent> = None;
    let stream_cancel = input.cancel.child_token();
    let terminal_tool = CancellationToken::new();
    let mut terminal_tool_accepted = false;
    let mut step_index = 0;

    // ---- provider stream ----
    // The drain now waits for the provider: background work that waited for it to yield runs.
    crate::yields::reached(&input.session_id);
    let stream_result: Result<(), AIError> = async {
        let options = oc_ai::StreamOptions {
            http: input.http_hook.clone(),
            web_socket: input.web_socket.clone(),
        };
        let mut stream = input
            .client
            .stream_opts(input.request.clone(), stream_cancel.clone(), options)
            .await?;
        loop {
            // Events of a read that already arrived are handled without yielding; only a wait for more provider
            // output lets the forked tool executions start (see `start_tools`).
            let next = match stream.next().now_or_never() {
                Some(next) => {
                    if terminal_tool.is_cancelled() {
                        terminal_tool_accepted = true;
                        break;
                    }
                    next
                }
                None => {
                    start_tools(&mut runs);
                    tokio::select! {
                        biased;
                        _ = terminal_tool.cancelled() => {
                            terminal_tool_accepted = true;
                            break;
                        }
                        next = stream.next() => next,
                    }
                }
            };
            let Some(item) = next else { break };
            let event = item?;
            if let LLMEvent::StepStart { index } = &event {
                step_index = *index;
            }
            if overflow.is_some() || publisher.has_provider_error() {
                continue;
            }
            if overflow_event(&event) && !publisher.record().output_started {
                overflow = Some(event);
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
                // Interrupting the step does not interrupt its tools by itself: `stop_tools` decides, per call.
                let cancel = CancellationToken::new();
                let stop = oc_tools::Stop::new();
                let call = ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    input: args.clone(),
                };
                let p = publisher.clone();
                let call_id = id.clone();
                let progress: Progress = Arc::new(move |m| {
                    let _ = p.progress(&call_id, m);
                });
                let tools = input.tools.clone();
                let c = cancel.clone();
                let st = stop.clone();
                let none = input.tool_choice_none;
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
                    match run {
                        ToolRun::Ok {
                            content,
                            metadata,
                            terminal,
                        } => match p.tool_execution(&call.id, &call.name, content, metadata) {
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
                        ToolRun::Failed { error, metadata } => {
                            match p.fail_tool(&call.id, error, metadata) {
                                Ok(_) => ToolRun::Ok {
                                    content: vec![],
                                    metadata: None,
                                    terminal: false,
                                },
                                Err(e) => ToolRun::Defect(e.to_string()),
                            }
                        }
                        other => other,
                    }
                }
                .boxed();
                runs.push(Run {
                    task: Some(task),
                    handle: None,
                    id: id.clone(),
                    cancel,
                    stop,
                });
            }
        }
        if terminal_tool_accepted {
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
        }
        Ok(())
    }
    .await;
    let _ = publisher.flush();
    let stream_interrupted = input.cancel.is_cancelled();
    let stream_failure = stream_result.err();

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

    // ---- join tools ----
    // Await every call, but watch for the first failure (upstream step.ts:206-227):
    // waiting for every tool hides a decline/defect behind a sibling that keeps
    // running, so the first Declined/Defect stops the rest (`stopTools`) instead of
    // waiting for them. Ordinary failures settle inside their own call and never
    // trip the watcher. During a handoff an interrupt-only sibling exit is not a
    // failure and must not stop its siblings mid-save.
    // Interrupted while waiting, the step stops its tools and still reads each exit
    // once all have ended, so what they raised while stopping counts; a user's stop
    // waits up to `COOPERATIVE_STOP` for the calls it asked to stop first.
    let handing_off = || input.handoff_prepared.as_ref().is_some_and(|f| f());
    let join = join_tool_runs(
        &mut runs,
        &input.cancel,
        stream_interrupted,
        &user_stop,
        &handing_off,
    )
    .await;
    let results = join.results;
    let interrupted_while_waiting = join.interrupted_while_waiting;

    let mut declines: Vec<(String, Option<String>)> = Vec::new();
    let mut tools_interrupted = interrupted_while_waiting;
    let mut tool_defect: Option<String> = None;
    for (r, result) in runs.drain(..).zip(results) {
        match result {
            ToolRun::Ok { terminal, .. } => terminal_tool_accepted |= terminal,
            ToolRun::Failed { .. } => {}
            ToolRun::Declined { question } => declines.push((r.id, question)),
            ToolRun::Interrupted => tools_interrupted = true,
            ToolRun::Defect(m) => {
                tool_defect.get_or_insert(m);
            }
        }
    }

    // AE-22: PTY handoff bypass.
    // A server handing its process daemon over leaves the step as a crash would: unsettled calls and no
    // step end. The next server settles them when the Session resumes and takes over the shell commands
    // still running for them. Any other interrupt settles the calls here.
    // Upstream (step.ts lines 190-196):
    //   if ((streamInterrupted || tools.interrupted) && tools.declines.length === 0
    //       && input.interruption?.() !== "user" && input.handoffPrepared?.() === true)
    //     return yield* Effect.interrupt
    let is_handoff = (stream_interrupted || tools_interrupted)
        && declines.is_empty()
        && input
            .interruption
            .as_ref()
            .is_none_or(|f| f() != Some(crate::coordinator::Reason::User))
        && input.handoff_prepared.as_ref().is_some_and(|f| f());
    if is_handoff {
        return Err(StepError::Interrupted);
    }

    // An interrupted stream is not a provider failure: upstream's stream exit is an interruption, not an
    // `AIError`, so the aborted request (`Request aborted`) must not be retried or reported
    // (session/runner/step.ts `llmFailure = streamFailure instanceof AIError ? ...`).
    let provider_failure = if stream_interrupted {
        None
    } else {
        stream_failure.clone()
    };

    // ---- media recovery (v2.4.6 step.ts:243-257) ----
    let media_failure = provider_failure.as_ref().filter(|f| {
        matches!(
            f.classification(),
            Some(FailureClassification::MediaLimit | FailureClassification::PayloadTooLarge)
        )
    });
    if !publisher.record().output_started
        && let (Some(failure), Some(recover)) = (media_failure, input.recover_media)
        && recover(failure.clone()).await
    {
        tracing::warn!(
            sessionID = %input.session_id,
            kind = failure.classification().map(|c| c.as_str()).unwrap_or_default(),
            message = %failure.message,
            "provider rejected request media; trimming older media and retrying"
        );
        return Ok(Outcome::TrimMedia);
    }

    // ---- overflow recovery ----
    let overflow_failure = overflow.is_some()
        || provider_failure.as_ref().is_some_and(|f| {
            f.is_context_overflow()
                || f.classification() == Some(FailureClassification::PayloadTooLarge)
        });
    if !publisher.record().output_started && overflow_failure && (input.recover_overflow)().await {
        tracing::warn!(sessionID = %input.session_id, "provider rejected the request as too long; compacting");
        return Ok(Outcome::Compacted);
    }
    if let Some(ev) = overflow.take() {
        publisher.publish(&ev).await?;
    }
    // ---- thinking signature recovery ----
    if !publisher.record().output_started
        && provider_failure
            .as_ref()
            .is_some_and(|f| f.classification() == Some(FailureClassification::InvalidReasoning))
        && input.sends_empty_signature
        && (input.recover_signature)().await
    {
        tracing::warn!(
            sessionID = %input.session_id,
            provider = %input.model.provider_id,
            model = %input.model.id,
            "provider rejected thinking with an empty signature; requiring signatures"
        );
        return Ok(Outcome::RequireSignature);
    }
    let recorded = publisher.record();
    let unknown_finish = stream_failure.is_none()
        && recorded
            .finish
            .as_ref()
            .is_some_and(|f| f.finish == FinishReason::Unknown);
    let llm_failure: Option<AIError> = provider_failure.clone().or_else(|| {
        unknown_finish.then(|| {
            AIError::new(
                ErrorKind::InvalidProviderOutput {
                    classification: Some("incomplete-stream".into()),
                    route: None,
                },
                "The provider response ended with an unknown finish reason.",
            )
        })
    });
    let llm_error = llm_failure
        .as_ref()
        .filter(|_| !recorded.provider_failed)
        .map(from_ai);
    if input.recover_continuation
        && llm_failure.as_ref().is_some_and(recovery_full)
        && !recorded.output_started
    {
        return Ok(Outcome::RecoverFull);
    }
    let retry = match (&llm_failure, &llm_error) {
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
            match (
                input.retry.decide_raw(f, retryable),
                &input.retry_hook,
                &llm_error,
            ) {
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
    };
    if let (Some(error), Some(decision)) = (&llm_error, retry)
        && !recorded.output_started
    {
        publisher.start_assistant().await?;
        return Ok(Outcome::Retry {
            error: error.clone(),
            decision,
            fresh_assistant: false,
        });
    }
    if let Some(e) = &llm_error {
        publisher.fail_assistant(e.clone()).await?;
    }
    for (id, question) in &declines {
        let message = if (input.location_closed)() {
            "Interaction cancelled because the location shut down".to_string()
        } else {
            question
                .clone()
                .unwrap_or_else(|| "The user declined this tool call".into())
        };
        publisher.fail_tool(id, aborted(&message), None)?;
    }
    let interrupted = !declines.is_empty() || stream_interrupted || tools_interrupted;
    let tool_failure = if interrupted {
        Some(aborted("Tool execution interrupted"))
    } else if let Some(d) = &tool_defect {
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
    if llm_error.is_some() || (stream_failure.is_none() && !recorded.provider_failed) {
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

    let record = publisher.record();
    if record.finish.is_some() || record.failure.is_some() {
        let start = start_snapshot.clone().await;
        let end = match &snapshots {
            Some(s) => s.capture().await,
            None => None,
        };
        let files = match (&start, &end, &snapshots) {
            (Some(a), Some(b), _) if a == b => Some(vec![]),
            (Some(a), Some(b), Some(s)) => s.files(a, b).await,
            _ => None,
        };
        // What an endpoint says it charged beats the catalog; a reported zero is authoritative.
        let usage = record.finish.as_ref().map(|f| {
            (
                f.cost
                    .unwrap_or_else(|| calculate_cost(&input.cost, &f.tokens)),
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
            input.bus.commit_one(SessionEvent::StepEnded {
                session_id: input.session_id.clone(),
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
    }

    if let (Some(error), Some(decision)) = (&llm_error, retry)
        && declines.is_empty()
        && !tools_interrupted
    {
        return Ok(Outcome::Retry {
            error: error.clone(),
            decision,
            fresh_assistant: true,
        });
    }
    if let Some(f) = stream_failure {
        if stream_interrupted {
            return Err(StepError::Interrupted);
        }
        return Err(StepError::Defect(f.into()));
    }
    if !declines.is_empty() {
        if (input.location_closed)() {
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
    if tools_interrupted {
        if let Some(d) = tool_defect {
            return Err(StepError::Defect(anyhow::anyhow!(d)));
        }
        return Err(StepError::Interrupted);
    }
    if let Some(f) = record.failure {
        return Err(StepError::Failed(StepFailed(f)));
    }
    if stream_interrupted {
        return Err(StepError::Interrupted);
    }
    let needs_continuation =
        !terminal_tool_accepted && !input.tool_choice_none && record.needs_continuation;
    if record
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
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    /// A tool runner driven by per-call scripts: each entry is (name, behavior).
    /// Behaviors: "decline" | "defect" | "fail" | "ok" | "block" (blocks until its
    /// cancel token fires, then records that it was cancelled). Shared flags let
    /// tests observe sibling cancellation without releasing any gate.
    struct Scripted {
        started: Arc<std::sync::Mutex<Vec<String>>>,
        completed: Arc<std::sync::Mutex<Vec<String>>>,
        cancelled: Arc<std::sync::Mutex<Vec<String>>>,
        block_released: Arc<AtomicBool>,
        interrupt_released: Arc<AtomicBool>,
    }

    impl Scripted {
        fn new() -> Scripted {
            Scripted {
                started: Arc::new(std::sync::Mutex::new(Vec::new())),
                completed: Arc::new(std::sync::Mutex::new(Vec::new())),
                cancelled: Arc::new(std::sync::Mutex::new(Vec::new())),
                block_released: Arc::new(AtomicBool::new(false)),
                interrupt_released: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    #[async_trait]
    impl ToolRunner for Scripted {
        async fn run(
            &self,
            call: ToolCall,
            _progress: Progress,
            cancel: CancellationToken,
            stop: oc_tools::Stop,
        ) -> ToolRun {
            let call_name = call.name.clone();
            self.started.lock().unwrap().push(call_name.clone());
            let result = match call.name.as_str() {
                "decline" => ToolRun::Declined { question: None },
                "defect" => ToolRun::Defect("boom".into()),
                "delayed-defect" => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    ToolRun::Defect("boom".into())
                }
                "fail" => ToolRun::Failed {
                    error: SessionError::new("tool.execution", "nope"),
                    metadata: None,
                },
                // Registers a stop listener (so a user stop is cooperative) but never
                // settles on it: only the cancel token ends it. Exercises grace expiry.
                "deaf" => {
                    let _listener = stop.listen().expect("deaf tool listener");
                    let cancelled = self.cancelled.clone();
                    let name = call.name.clone();
                    cancel.cancelled().await;
                    cancelled.lock().unwrap().push(name);
                    ToolRun::Interrupted
                }
                // Returns Interrupted once the test releases it (handoff trip test).
                "interrupt" => {
                    let released = self.interrupt_released.clone();
                    loop {
                        if released.load(Ordering::Relaxed) {
                            return ToolRun::Interrupted;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                }
                "cooperative" => {
                    let listener = stop.listen().expect("cooperative tool listener");
                    let cancelled = self.cancelled.clone();
                    let name = call.name.clone();
                    tokio::select! {
                        _ = listener.stopped() => ToolRun::Ok {
                            content: vec![],
                            metadata: None,
                            terminal: false,
                        },
                        _ = cancel.cancelled() => {
                            cancelled.lock().unwrap().push(name);
                            ToolRun::Interrupted
                        }
                    }
                }
                "block" => {
                    let released = self.block_released.clone();
                    let cancelled = self.cancelled.clone();
                    let name = call.name.clone();
                    let fut = async move {
                        loop {
                            if released.load(Ordering::Relaxed) {
                                return ToolRun::Ok {
                                    content: vec![],
                                    metadata: None,
                                    terminal: false,
                                };
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        }
                    };
                    tokio::select! {
                        run = fut => run,
                        _ = cancel.cancelled() => {
                            cancelled.lock().unwrap().push(name);
                            ToolRun::Interrupted
                        }
                    }
                }
                _ => ToolRun::Ok {
                    content: vec![],
                    metadata: None,
                    terminal: false,
                },
            };
            self.completed.lock().unwrap().push(call_name);
            result
        }
    }

    fn calls(names: &[&str]) -> Vec<ToolCall> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| ToolCall {
                id: format!("call-{i}-{name}"),
                name: name.to_string(),
                input: serde_json::Value::Null,
            })
            .collect()
    }

    /// Drains `runs` against `watch` exactly like attempt_inner's join section:
    /// first Declined/Defect (or non-handoff Interrupted) stops the siblings.
    async fn join_runs(runs: &mut [Run], handoff: bool) -> Vec<ToolRun> {
        use futures::StreamExt;
        start_tools(runs);
        let tokens: Vec<CancellationToken> = runs.iter().map(|r| r.cancel.clone()).collect();
        let mut watch: futures::stream::FuturesUnordered<
            futures::future::BoxFuture<'static, (usize, ToolRun)>,
        > = futures::stream::FuturesUnordered::new();
        for (index, r) in runs.iter_mut().enumerate() {
            let handle = r.handle.take();
            watch.push(
                async move {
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
        while finished < runs.len() {
            let Some((index, run)) = watch.next().await else {
                break;
            };
            finished += 1;
            let trips = matches!(run, ToolRun::Declined { .. } | ToolRun::Defect(_))
                || (!handoff && matches!(run, ToolRun::Interrupted));
            slots[index] = Some(run);
            if trips && finished < runs.len() {
                stop_tools(runs, false);
                for t in &tokens {
                    t.cancel();
                }
                while let Some((i, r)) = watch.next().await {
                    slots[i] = Some(r);
                }
                break;
            }
        }
        slots
            .into_iter()
            .map(|slot| slot.unwrap_or(ToolRun::Interrupted))
            .collect()
    }

    fn runs_for(runner: &Arc<Scripted>, names: &[&str]) -> Vec<Run> {
        calls(names)
            .into_iter()
            .map(|call| {
                let cancel = CancellationToken::new();
                let stop = oc_tools::Stop::new();
                let runner2 = runner.clone();
                let c = cancel.clone();
                let st = stop.clone();
                let task = async move { runner2.run(call, Arc::new(|_| {}), c, st).await }.boxed();
                Run {
                    task: Some(task),
                    handle: None,
                    id: format!("id-{}", names.first().copied().unwrap_or("")),
                    cancel,
                    stop,
                }
            })
            .collect()
    }

    #[tokio::test]
    async fn step_declined_tool_stops_running_sibling() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["block", "decline"]);
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            join_runs(&mut runs, false),
        )
        .await
        .expect("step must not wait for the blocked sibling");
        assert!(
            runner
                .cancelled
                .lock()
                .unwrap()
                .iter()
                .any(|n| n == "block"),
            "blocked sibling was cancelled: {:?}",
            runner.cancelled.lock().unwrap()
        );
        assert!(
            results
                .iter()
                .any(|r| matches!(r, ToolRun::Declined { .. })),
            "decline classified"
        );
    }

    #[tokio::test]
    async fn step_defect_tool_stops_running_sibling() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["block", "defect"]);
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            join_runs(&mut runs, false),
        )
        .await
        .expect("step must not wait for the blocked sibling");
        assert!(
            runner
                .cancelled
                .lock()
                .unwrap()
                .iter()
                .any(|n| n == "block"),
            "blocked sibling was cancelled on defect"
        );
        assert!(results.iter().any(|r| matches!(r, ToolRun::Defect(_))));
    }

    #[tokio::test]
    async fn step_failed_tool_does_not_stop_sibling() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["fail", "ok"]);
        let results = join_runs(&mut runs, false).await;
        assert!(
            runner.cancelled.lock().unwrap().is_empty(),
            "ordinary failure must not cancel siblings: {:?}",
            runner.cancelled.lock().unwrap()
        );
        assert!(results.iter().any(|r| matches!(r, ToolRun::Failed { .. })));
        assert!(results.iter().any(|r| matches!(r, ToolRun::Ok { .. })));
    }

    async fn wait_for_started(runner: &Scripted, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if runner.started.lock().unwrap().len() >= count {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("tool calls started");
    }

    async fn collect_runs(runs: &mut [Run]) -> Vec<ToolRun> {
        let handles: Vec<_> = runs
            .iter_mut()
            .filter_map(|run| run.handle.take())
            .collect();
        tokio::time::timeout(std::time::Duration::from_secs(2), async move {
            let mut results = Vec::with_capacity(handles.len());
            for handle in handles {
                results.push(handle.await.expect("tool task must not panic"));
            }
            results
        })
        .await
        .expect("cancelled tools settle promptly")
    }

    #[tokio::test]
    async fn user_stop_cooperates_with_listeners_and_interrupts_other_tools() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["cooperative", "block"]);
        start_tools(&mut runs);
        wait_for_started(&runner, 2).await;

        assert!(
            !stop_tools(&mut runs, true),
            "a registered stop listener means the stop is cooperative"
        );
        let results = collect_runs(&mut runs).await;
        assert!(
            results
                .iter()
                .any(|result| matches!(result, ToolRun::Ok { .. }))
        );
        assert!(
            results
                .iter()
                .any(|result| matches!(result, ToolRun::Interrupted))
        );
        assert_eq!(
            *runner.cancelled.lock().unwrap(),
            vec!["block".to_string()],
            "only the non-listening sibling is immediately interrupted"
        );
    }

    #[tokio::test]
    async fn non_user_teardown_interrupts_even_cooperative_tools() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["cooperative", "block"]);
        start_tools(&mut runs);
        wait_for_started(&runner, 2).await;

        assert!(
            stop_tools(&mut runs, false),
            "teardown interrupts every tool immediately"
        );
        let results = collect_runs(&mut runs).await;
        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .all(|result| matches!(result, ToolRun::Interrupted))
        );
        let mut cancelled = runner.cancelled.lock().unwrap().clone();
        cancelled.sort();
        assert_eq!(
            cancelled,
            vec!["block".to_string(), "cooperative".to_string()]
        );
    }

    #[tokio::test]
    async fn stopping_before_start_never_runs_queued_tool_futures() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["ok", "block"]);
        assert!(stop_tools(&mut runs, false));
        start_tools(&mut runs);
        assert!(runner.started.lock().unwrap().is_empty());
        assert!(runs.iter().all(|run| run.handle.is_none()));
    }

    #[tokio::test]
    async fn step_user_stop_lets_listening_tool_settle_cooperatively() {
        // A run whose stop listener is registered: stop_tools(user=true) must
        // trigger it and report cooperative (no immediate cancel).
        let stop = oc_tools::Stop::new();
        let listener = stop.listen().expect("listener");
        assert!(stop.trigger(), "trigger reports a waiting listener");
        // Listener resolves (would settle its own call).
        let mut fut = Box::pin(listener.stopped());
        assert!(matches!(
            fut.as_mut()
                .poll(&mut Context::from_waker(&futures::task::noop_waker())),
            Poll::Ready(())
        ));
        assert!(
            stop.listen().is_some(),
            "late listen still available (already triggered)"
        );
    }

    // ---- production join (`join_tool_runs`, extracted from `attempt_inner`) ----

    #[tokio::test]
    async fn production_grace_expiry_interrupts_a_deaf_sibling() {
        // Paused clock: the 5s cooperative-stop grace is virtual time. A user stop
        // cooperates with listening tools (`stop_tools` returns false), but `deaf`
        // never settles on its listener, so grace expiry must interrupt it via its
        // cancel token; the non-listening sibling is interrupted immediately.
        tokio::time::pause();
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["deaf", "block"]);
        start_tools(&mut runs);
        let cancel = CancellationToken::new();
        let join_cancel = cancel.clone();
        let join = tokio::spawn(async move {
            join_tool_runs(&mut runs, &join_cancel, false, &|| true, &|| false).await
        });
        wait_for_started(&runner, 2).await;
        cancel.cancel();
        let outcome = join.await.expect("join task");
        assert!(outcome.interrupted_while_waiting);
        assert_eq!(outcome.results.len(), 2);
        assert!(
            outcome
                .results
                .iter()
                .all(|r| matches!(r, ToolRun::Interrupted)),
            "results mismatch"
        );
        let mut cancelled = runner.cancelled.lock().unwrap().clone();
        cancelled.sort();
        assert_eq!(cancelled, vec!["block".to_string(), "deaf".to_string()]);
    }

    #[tokio::test]
    async fn production_decline_trips_grace_and_listening_sibling_settles_uninterrupted() {
        let runner = Arc::new(Scripted::new());
        let mut runs = runs_for(&runner, &["decline", "cooperative"]);
        start_tools(&mut runs);
        let cancel = CancellationToken::new();
        let outcome = join_tool_runs(&mut runs, &cancel, false, &|| true, &|| false).await;
        assert!(!outcome.interrupted_while_waiting);
        assert!(
            matches!(outcome.results[0], ToolRun::Declined { .. }),
            "first result must be the decline"
        );
        assert!(
            matches!(outcome.results[1], ToolRun::Ok { .. }),
            "cooperative sibling must settle Ok"
        );
        assert!(
            runner.cancelled.lock().unwrap().is_empty(),
            "cooperative sibling settled inside the grace window, never interrupted: {:?}",
            runner.cancelled.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn production_defect_and_sibling_completion_settle_in_call_order() {
        // Simultaneous completion/failure: a defect trips the stop, but a
        // sibling that settles Ok inside the cooperative grace keeps its Ok
        // result, and results stay in call order regardless of which lands
        // first (defect-first and completion-first orderings).
        for names in [
            &["defect", "cooperative"][..],
            &["cooperative", "defect"][..],
        ] {
            let runner = Arc::new(Scripted::new());
            let mut runs = runs_for(&runner, names);
            start_tools(&mut runs);
            let cancel = CancellationToken::new();
            let outcome = join_tool_runs(&mut runs, &cancel, false, &|| true, &|| false).await;
            assert!(!outcome.interrupted_while_waiting, "{names:?}");
            for (slot, name) in outcome.results.iter().zip(names.iter()) {
                if *name == "defect" {
                    assert!(
                        matches!(slot, ToolRun::Defect(m) if m == "boom"),
                        "{names:?}: defect slot must preserve the defect"
                    );
                } else {
                    assert!(
                        matches!(slot, ToolRun::Ok { .. }),
                        "{names:?}: sibling completion must be preserved"
                    );
                }
            }
            assert!(
                runner.cancelled.lock().unwrap().is_empty(),
                "{names:?}: sibling settled inside grace, never interrupted"
            );
        }
    }

    #[tokio::test]
    async fn production_handoff_interrupted_sibling_does_not_stop_the_rest() {
        // During a handoff, an Interrupted exit is not a failure: it must not stop its
        // sibling. Without the handoff flag the same exit trips the stop immediately.
        for handing_off in [true, false] {
            let runner = Arc::new(Scripted::new());
            let mut runs = runs_for(&runner, &["interrupt", "block"]);
            start_tools(&mut runs);
            let cancel = CancellationToken::new();
            let join_cancel = cancel.clone();
            let runner2 = runner.clone();
            let join = tokio::spawn(async move {
                join_tool_runs(&mut runs, &join_cancel, false, &|| false, &move || {
                    handing_off
                })
                .await
            });
            wait_for_started(&runner2, 2).await;
            runner.interrupt_released.store(true, Ordering::Relaxed);
            // Give the join loop its turn to process the Interrupted result.
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                if !runner.cancelled.lock().unwrap().is_empty() {
                    break;
                }
            }
            if handing_off {
                assert!(
                    runner.cancelled.lock().unwrap().is_empty(),
                    "handoff: interrupted sibling must not stop the block sibling"
                );
                runner.block_released.store(true, Ordering::Relaxed);
            }
            let outcome = join.await.expect("join task");
            assert!(
                matches!(outcome.results[0], ToolRun::Interrupted),
                "interrupt sibling must be Interrupted"
            );
            if handing_off {
                assert!(
                    matches!(outcome.results[1], ToolRun::Ok { .. }),
                    "cooperative sibling must settle Ok"
                );
                assert!(runner.cancelled.lock().unwrap().is_empty());
            } else {
                assert!(
                    matches!(outcome.results[1], ToolRun::Interrupted),
                    "tripped sibling must be Interrupted"
                );
                assert_eq!(*runner.cancelled.lock().unwrap(), vec!["block".to_string()]);
            }
        }
    }

    /// End-to-end provider-stream run: a defect that lands after its sibling completed.
    #[tokio::test]
    async fn provider_stream_defect_is_reported_after_sibling_completion() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let body = concat!(
            "data: {\"id\":\"chatcmpl-h7\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-test\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
            "{\"index\":0,\"id\":\"call-defect\",\"type\":\"function\",\"function\":{\"name\":\"delayed-defect\",\"arguments\":\"{}\"}},",
            "{\"index\":1,\"id\":\"call-sibling\",\"type\":\"function\",\"function\":{\"name\":\"sibling-ok\",\"arguments\":\"{}\"}}",
            "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        ).as_bytes().to_vec();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let headers = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            socket.shutdown().await.unwrap();
        });

        let route = oc_ai::Route::new(
            "h7-openai-chat",
            oc_ai::protocols::openai_chat::protocol(),
            oc_ai::Endpoint::new(Some(&origin), "/chat/completions"),
            oc_ai::route::Framing::SseWithDone,
        )
        .initial_provider("openai", Some("openai"));
        let language_model = route.model("gpt-test").unwrap();
        let request = LLMRequest::new(language_model).prompt("run both tools");
        let model = ModelRef {
            id: "gpt-test".into(),
            provider_id: "openai".into(),
            variant: None,
        };

        let db = oc_storage::Database::memory().unwrap();
        db.with(|conn| conn.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated)
               VALUES ('ses_h7', 'global', 'h7', '/', '2.4.6', 1, 1);"
        )).unwrap();
        let bus = Bus::new(db);
        let runner = Arc::new(Scripted::new());
        let mut events = bus.subscribe();
        let mut retry = Policy::default();

        let result = attempt(Input {
            bus: bus.clone(),
            client: Client::with_http_client(reqwest::Client::new()),
            session_id: "ses_h7".into(),
            assistant_message_id: "msg_h7".into(),
            agent: "build".into(),
            model,
            provider_metadata_key: "openai".into(),
            cost: vec![],
            request,
            tool_choice_none: false,
            tools: runner.clone(),
            snapshots: None,
            recover_continuation: false,
            retry: &mut retry,
            cancel: CancellationToken::new(),
            location_closed: Arc::new(|| false),
            interruption: None,
            handoff_prepared: None,
            retry_attempt: None,
            retry_hook: None,
            http_hook: None,
            web_socket: None,
            recover_overflow: Box::new(|| async { false }.boxed()),
            recover_media: None,
            recover_signature: Box::new(|| async { false }.boxed()),
            sends_empty_signature: false,
        })
        .await;

        server.await.unwrap();
        // Upstream v2.4.6 step.ts:418-424: a defect that interrupted no sibling fails its own call and the
        // step completes (see `step_settlement_tests` for the exact event order).
        assert!(
            matches!(
                result,
                Ok(Outcome::Completed {
                    needs_continuation: true
                })
            ),
            "expected a completed step, got {}",
            if result.is_ok() { "Ok" } else { "Err" }
        );
        let mut started = runner.started.lock().unwrap().clone();
        started.sort();
        assert_eq!(
            started,
            vec!["delayed-defect".to_string(), "sibling-ok".to_string()]
        );
        assert_eq!(
            *runner.completed.lock().unwrap(),
            vec!["sibling-ok".to_string(), "delayed-defect".to_string()],
            "the stream-driven sibling must complete before the defect, while result slots remain in provider call order"
        );
        assert!(
            runner.cancelled.lock().unwrap().is_empty(),
            "already-completed sibling must not be cancelled"
        );
        let mut observed = Vec::new();
        while let Ok(event) = events.try_recv() {
            observed.push(event.kind.clone());
        }
        assert!(
            observed.iter().any(|kind| kind == "session.step.started"),
            "step start event missing: {observed:?}"
        );
        assert!(
            observed.iter().any(|kind| kind == "session.step.ended"),
            "defect must settle the assistant step: {observed:?}"
        );
        assert!(
            observed.iter().any(|kind| kind == "session.tool.failed"),
            "defect must be published as a failed tool result: {observed:?}"
        );
    }
}
