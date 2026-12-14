//! Local tool execution during a step: start, stop, fork, publish results and join.

use super::stream::{StreamCtx, aborted};
use super::{Progress, ToolCall, ToolRun, panic_message};
use crate::publisher::{Publisher, StepRecord};
use futures::StreamExt;
use futures::future::FutureExt;
use oc_schema::types::SessionError;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) struct Run {
    /// The execution, until it is started (`start_tools`).
    pub(super) task: Option<futures::future::BoxFuture<'static, ToolRun>>,
    pub(super) handle: Option<tokio::task::JoinHandle<ToolRun>>,
    pub(super) id: String,
    /// Interrupts the execution.
    pub(super) cancel: CancellationToken,
    /// The call's cooperative stop (`makeCancel`).
    pub(super) stop: oc_tools::Stop,
}

/// How long a user's stop waits for the tools it asked to stop before interrupting them (`COOPERATIVE_STOP`).
pub const COOPERATIVE_STOP: std::time::Duration = std::time::Duration::from_secs(5);

/// `stopTools`: a user's stop asks each tool awaiting its stop to settle its own call and interrupts every other
/// tool; any other interruption interrupts them all. Executions not started yet never run. Returns whether every
/// call was interrupted at once (nothing to wait for cooperatively).
pub(super) fn stop_tools(runs: &mut [Run], user: bool) -> bool {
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
pub(super) fn start_tools(runs: &mut [Run]) {
    for r in runs.iter_mut() {
        if let Some(task) = r.task.take() {
            // The forked fiber keeps the drain's trace.
            r.handle = Some(tokio::spawn(oc_util::trace::inherit(task)));
        }
    }
}

/// Tool calls that ended the step abnormally.
pub(super) struct ToolOutcomes {
    pub(super) declines: Vec<(String, Option<String>)>,
    pub(super) tools_interrupted: bool,
    pub(super) tool_defect: Option<String>,
}

/// Builds the (not yet started) execution of one local tool call.
pub(super) fn fork_tool_run(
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
pub(super) async fn join_and_collect(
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

/// Fails each declined call with the user's answer, or the shutdown notice when the location closed.
pub(super) fn fail_declined_calls(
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
pub(super) async fn fail_unsettled_calls(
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

/// What the join section decided (extracted from `attempt_inner`).
pub(super) struct JoinOutcome {
    pub(super) results: Vec<ToolRun>,
    pub(super) interrupted_while_waiting: bool,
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
pub(super) async fn join_tool_runs(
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
