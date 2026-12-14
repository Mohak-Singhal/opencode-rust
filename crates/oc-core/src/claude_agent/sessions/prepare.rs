//! Preparing a request: sync decision, branching, restart and opening the `claude` process.

use super::super::process::{Options, PendingTools, ToolServer};
use super::super::session::ClaudeSession;
use super::super::sync::Record;
use super::super::{convert, js, sync};
use super::entry::{Continuation, Entry, Live, arm_idle, interrupt, stop};
use super::isolation::base_env;
use super::ports::Context;
use super::request::{Request, config_dir, record_key};
use super::{CANCELLED, Registry, START};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) async fn get_record(
    ctx: &Context,
    session_id: &str,
    config_dir: Option<&str>,
) -> Option<Record> {
    Record::decode(
        ctx.storage
            .get(&record_key(session_id, config_dir))
            .await
            .as_ref(),
    )
}

/// `ClaudeQueryOptions.session(...)`.
fn session_options(
    ctx: &Context,
    executable: String,
    bun: Option<PathBuf>,
    request: &Request,
    pending: Arc<PendingTools>,
    resume: Option<String>,
) -> Options {
    let mut env = base_env(ctx.io.env(), &request.connection);
    if let Some(max) = request.max_output_tokens {
        env.insert("CLAUDE_CODE_MAX_OUTPUT_TOKENS".into(), js::number(max));
    }
    let tools = (!request.tools.is_empty())
        .then(|| ToolServer::new(request.tools.clone(), pending.clone()));
    let session_id = resume.is_none().then(|| uuid::Uuid::new_v4().to_string());
    Options {
        executable,
        bun,
        cwd: Some(ctx.directory.clone()),
        env,
        model: Some(request.model.clone()),
        effort: request.effort.clone(),
        resume,
        session_id,
        include_partial_messages: true,
        persist: request.session_id.is_some(),
        system: request.system.clone(),
        hooks: Some(pending),
        tools,
        native_tools: request.native_tools.clone(),
        max_turns: request.max_turns,
        thinking_disabled: request.thinking_disabled,
    }
}

pub(super) async fn open(
    ctx: &Context,
    entry: &Arc<Entry>,
    request: &Request,
    cancel: &CancellationToken,
) -> Result<Arc<Live>, String> {
    let starting = entry.process().is_none();
    if starting {
        let Some(executable) = ctx.io.which() else {
            ctx.reporter.missing();
            return Err("Install Claude Code and run `claude auth login` first".into());
        };
        let pending = PendingTools::new();
        let resume = entry
            .data
            .lock()
            .record
            .as_ref()
            .map(|r| r.claude_session_id.clone());
        let bun = if super::super::process::is_script(&executable) {
            ctx.io.bun().await
        } else {
            None
        };
        let session = ClaudeSession::start(session_options(
            ctx,
            executable,
            bun,
            request,
            pending.clone(),
            resume,
        ));
        entry.data.lock().process = Some(Arc::new(Live {
            session,
            pending,
            model: Mutex::new(request.model.clone()),
            effort: Mutex::new(request.effort.clone()),
            launch: request.launch(),
            waiting: Mutex::new(None),
        }));
    }
    let live = entry.process().expect("the process was just recorded");
    // A cancel can only land while waiting for ready, so a started process is always recorded and stopped.
    let probe = tokio::select! {
        ready = tokio::time::timeout(START, live.session.ready()) => match ready {
            Ok(ready) => ready,
            Err(_) => Err("claude did not start within 60 seconds".into()),
        },
        _ = cancel.cancelled() => Err(CANCELLED.into()),
    };
    let probe = match probe {
        Ok(probe) => probe,
        Err(error) => {
            stop(entry).await;
            return Err(error);
        }
    };
    // A new process reports its version, login and models, which keeps the model list current without a separate check.
    if starting {
        ctx.reporter.ready(probe);
    }
    // Apply controls before sending input or releasing parked tool results.
    let model = live.model.lock().clone();
    if model != request.model {
        live.session.set_model(&request.model).await?;
        *live.model.lock() = request.model.clone();
    }
    let effort = live.effort.lock().clone();
    if effort != request.effort {
        live.session.set_effort(request.effort.as_deref()).await?;
        *live.effort.lock() = request.effort.clone();
    }
    Ok(live)
}

impl Registry {
    pub(super) async fn release(&self, ctx: &Context, entry: &Arc<Entry>, request: &Request) {
        entry.data.lock().active = None;
        if request.session_id.is_none() {
            stop(entry).await;
            let session_id = entry
                .data
                .lock()
                .record
                .as_ref()
                .map(|r| r.claude_session_id.clone());
            if let Some(session_id) = session_id
                && let Err(error) = ctx.io.remove(&session_id, config_dir(request)).await
            {
                tracing::warn!(%error, "failed to remove a Claude side-call transcript");
            }
            self.temporary.lock().retain(|e| !Arc::ptr_eq(e, entry));
            return;
        }
        // A turn waiting for tool results is still busy. Subagents, permission prompts and questions can take longer
        // than IDLE_MS, so idle() starts the timer once OpenCode stops running the session.
        if entry.process().is_some_and(|p| p.waiting.lock().is_some()) {
            return;
        }
        arm_idle(entry);
    }

    pub(super) async fn branch(
        &self,
        ctx: &Context,
        entry: &Arc<Entry>,
        request: &Request,
        source: Option<Record>,
    ) -> Result<usize, String> {
        let Some(source) = source else { return Ok(0) };
        let Some(boundary) = sync::boundary(&request.prompt, Some(&source)) else {
            return Ok(0);
        };
        // Validate catch-up input before creating a forked transcript on disk.
        sync::catch_up(&request.prompt, boundary.start)?;
        let Some(fork) = ctx
            .io
            .fork(
                &source.claude_session_id,
                &boundary.message_id,
                config_dir(request),
            )
            .await?
        else {
            return Ok(0);
        };
        let history = boundary
            .history
            .iter()
            .map(|c| sync::Checkpoint {
                hash: c.hash.clone(),
                claude_message_id: c
                    .claude_message_id
                    .as_ref()
                    .and_then(|id| fork.messages.get(id).cloned()),
            })
            .collect();
        entry.data.lock().record = Some(Record {
            claude_session_id: fork.session_id,
            history: Some(history),
            interrupted: None,
        });
        Ok(boundary.start)
    }

    pub(super) async fn snapshot(
        &self,
        ctx: &Context,
        entry: &Arc<Entry>,
        request: &Request,
    ) -> Result<usize, String> {
        let Some(source_id) = request.source_id.clone() else {
            return Ok(0);
        };
        let source = self.entries.lock().get(&source_id).cloned();
        let copy = async {
            let live = source.as_ref().and_then(|s| s.data.lock().record.clone());
            let record = match live {
                Some(record) => Some(record),
                None => get_record(ctx, &source_id, config_dir(request)).await,
            };
            self.branch(ctx, entry, request, record).await
        };
        // Hold the source only while copying its settled prefix, never during side-call inference.
        match &source {
            Some(source) if !Arc::ptr_eq(source, entry) => {
                let _guard = source.lock.lock().await;
                copy.await
            }
            _ => copy.await,
        }
    }

    pub(super) async fn prepare(
        &self,
        ctx: &Context,
        entry: &Arc<Entry>,
        request: &Request,
    ) -> Result<(usize, Option<Continuation>), String> {
        // Retire an exited or incompatible process first: once we continue its parked turn, open() must not replace it.
        // A launch change waits for a parked turn to end: stopping it makes Claude Code record the waiting tool calls as
        // refused by the user. A step without tools (the step limit) still stops it, since the old process offers them.
        if let Some(process) = entry.process() {
            let parked = process.waiting.lock().is_some()
                && process.session.running()
                && !request.tools.is_empty();
            if process.session.ended() || (process.launch != request.launch() && !parked) {
                stop(entry).await;
            }
        }
        let Some(session_id) = request.session_id.clone() else {
            let start = self.snapshot(ctx, entry, request).await?;
            return Ok((start, None));
        };
        let dir = config_dir(request).map(str::to_string);
        {
            let mut data = entry.data.lock();
            if data.config_dir != dir {
                data.config_dir = dir.clone();
                data.record = None;
            }
        }
        if entry.data.lock().record.is_none() {
            let record = get_record(ctx, &session_id, dir.as_deref()).await;
            entry.data.lock().record = record;
        }
        let record = entry.data.lock().record.clone();
        let decision = sync::decide(&request.prompt, record.as_ref());
        let start = match decision.kind {
            sync::DecisionKind::Fresh | sync::DecisionKind::Changed => {
                stop(entry).await;
                let previous = entry.data.lock().record.take();
                if decision.kind == sync::DecisionKind::Changed {
                    self.branch(ctx, entry, request, previous).await?
                } else if previous.is_none() {
                    self.snapshot(ctx, entry, request).await?
                } else {
                    decision.start
                }
            }
            _ => {
                if entry.process().is_some() || record.is_none() {
                    decision.start
                } else {
                    let claude = record
                        .as_ref()
                        .map(|r| r.claude_session_id.clone())
                        .unwrap_or_default();
                    if ctx.io.session_exists(&claude, dir.as_deref()).await? {
                        decision.start
                    } else {
                        entry.data.lock().record = None;
                        0
                    }
                }
            }
        };
        let Some(live) = entry.process() else {
            return Ok((start, None));
        };
        let waiting = live.waiting.lock().clone();
        let Some(waiting) = waiting.filter(|_| live.session.running()) else {
            return Ok((start, None));
        };
        let collected = convert::collect(&request.prompt, start)?;
        let mut continuation = Continuation {
            end: collected.end,
            results: vec![],
        };
        for id in waiting {
            let Some(result) = collected.results.get(&id) else {
                stop(entry).await;
                entry.data.lock().record = None;
                return Ok((0, None));
            };
            continuation.results.push((id, result.clone()));
        }
        if collected.aborted {
            // A stopped OpenCode turn needs a fresh Claude turn; addUser would only steer the old one.
            // After a launch change it also needs a new process.
            if live.launch == request.launch() {
                interrupt(entry).await?;
            } else {
                stop(entry).await;
            }
            return Ok((start, None));
        }
        Ok((start, Some(continuation)))
    }
}
