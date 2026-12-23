//! The call flow of `ShellTool`: invocation, start, interruption and timeout settlement.

use super::job::expanded_code_mode_output;
use super::{
    Input, ShellJob, ShellOutput, ShellTool, StopOnDrop, background_result, job, result_messages,
    spawn_notifier, tool_result, wall_time_seconds,
};
use crate::host::{JobBlockResult, JobRecovery, JobStart, JobStatus, ShellInvocation};
use crate::shell::result as shell_result;
use crate::tool::{ErrorCause, ToolContext, ToolError, ToolResult, meta};
use futures::FutureExt;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

impl ShellTool {
    /// Builds the shell invocation: environment, `shell.create.before` hook, and agent markers.
    pub(super) async fn build_invocation(
        &self,
        input: &Input,
        ctx: &ToolContext,
        timeout: u64,
        leaf: &str,
    ) -> Result<ShellInvocation, ToolError> {
        let shell = Self::compatible_shell(ctx);
        let base_env: HashMap<String, String> = if ctx.workspace_id.is_some() {
            HashMap::new()
        } else {
            match ctx.host.session_environment(&ctx.session_id).await {
                Some(env) => env,
                None => std::env::vars().collect(),
            }
        };
        let mut invocation = ShellInvocation {
            command: input.command.clone(),
            cwd: input
                .workdir
                .clone()
                .unwrap_or_else(|| ctx.directory.to_string_lossy().into_owned()),
            timeout,
            shell,
            env: base_env,
        };
        // Non-interactive defaults for pipe-backed shell commands (#72433).
        // Interactive PTYs keep their own terminal settings.
        for (key, value) in [
            ("TERM", "dumb"),
            ("NO_COLOR", "1"),
            ("COLORTERM", ""),
            ("PAGER", "cat"),
            ("GIT_PAGER", "cat"),
            ("GH_PAGER", "cat"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_EDITOR", "false"),
            ("GIT_SEQUENCE_EDITOR", "false"),
            ("DEBIAN_FRONTEND", "noninteractive"),
            ("CARGO_TERM_PROGRESS_WHEN", "never"),
            ("PIP_NO_INPUT", "1"),
            ("PIP_PROGRESS_BAR", "off"),
            ("OPENCODE_TERMINAL", "1"),
        ] {
            invocation.env.insert(key.into(), value.into());
        }
        ctx.host
            .shell_create_before(&mut invocation)
            .await
            .map_err(|m| ToolError::with_cause(leaf.to_string(), ErrorCause::Error(m)))?;
        invocation.env.insert("AGENT".into(), "1".into());
        invocation.env.insert("OPENCODE".into(), "1".into());
        if invocation.env.get("AI_AGENT").is_none_or(|v| v.is_empty()) {
            invocation.env.insert("AI_AGENT".into(), "opencode".into());
        }
        invocation
            .env
            .insert("OPENCODE_SESSION_ID".into(), ctx.session_id.clone());
        Ok(invocation)
    }

    /// Waits for an automation's command to settle and turns its result into the tool result.
    pub(super) async fn automation_result(
        &self,
        ctx: &ToolContext,
        info: oc_schema::message::ShellInfo,
        final_timeout: u64,
        leaf: String,
        interrupted: &mut StopOnDrop,
    ) -> Result<ToolResult, ToolError> {
        let result = self
            .service
            .result(&info, ctx.config.max_lines(), ctx.config.max_bytes())
            .await;
        interrupted.armed = false;
        if result.capture.is_none() {
            return Err(ToolError::with_cause(
                leaf,
                ErrorCause::Error("Command failed".into()),
            ));
        }
        let completed = result
            .info
            .time
            .completed
            .unwrap_or_else(crate::util::now_ms);
        let truncated = result
            .capture
            .as_ref()
            .is_some_and(|capture| capture.truncated);
        let base = shell_result::output(&result);
        let structured_base =
            expanded_code_mode_output(&self.service, &info, &base, ctx.codemode).await;
        let output = ShellOutput {
            base,
            structured_base,
            shell_id: Some(info.id),
            running: false,
            wall_time_seconds: wall_time_seconds(result.info.time.started, completed),
            output_path: truncated.then_some(result.info.file.clone()),
            pid: result.info.pid,
        };
        let timeout = output.base.timeout == Some(true);
        let error = timeout.then(|| result_messages(&output, Some(final_timeout)).join("\n\n"));
        let result = tool_result(output, Some(final_timeout));
        match error {
            Some(error) => Err(ToolError::with_cause(leaf, ErrorCause::Error(error))),
            None => Ok(result),
        }
    }

    /// The call once its command started: starts its job, then moves it to the background or waits for it.
    #[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
    pub(super) async fn started(
        &self,
        info: oc_schema::message::ShellInfo,
        background: bool,
        final_timeout: u64,
        leaf: String,
        listener: Option<&crate::tool::StopListener>,
        interrupted: &mut StopOnDrop,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let stopped = || async move {
            match listener {
                Some(listener) => listener.stopped().await,
                None => std::future::pending().await,
            }
        };
        // `finalTimeout`: the limit the invocation ended up with, cleared once the command moves to the background,
        // so the notices say how long it waited.
        let final_timeout = Arc::new(AtomicU64::new(final_timeout));
        let ShellJob {
            run,
            settled: settled_rx,
        } = job(
            self.service.clone(),
            info.clone(),
            ctx.config.max_lines(),
            ctx.config.max_bytes(),
            ctx.codemode,
            Some(final_timeout.clone()),
        );
        let job = ctx
            .host
            .job_start(JobStart {
                id: info.id.clone(),
                kind: "shell".into(),
                title: Some(info.command.clone()),
                metadata: meta(vec![
                    ("sessionID", json!(ctx.session_id)),
                    ("shellID", json!(info.id)),
                ]),
                recovery: Some(JobRecovery::Shell {
                    session_id: ctx.session_id.clone(),
                    shell_id: info.id.clone(),
                    command: info.command.clone(),
                }),
                run,
            })
            .await
            .map_err(|m| ToolError::with_cause(leaf.clone(), ErrorCause::Error(m)))?;
        interrupted.job = Some((ctx.host.clone(), job.id.clone()));
        // Stopped while the command was starting: stop it now.
        if listener.is_some_and(|l| l.stopped().now_or_never().is_some()) {
            return Err(self.cancelled(&ctx, &info, &job.id).await);
        }

        if background {
            let _ = ctx.host.job_background(&job.id).await;
            spawn_notifier(
                &ctx,
                job.id.clone(),
                info.id.clone(),
                info.command.clone(),
                settled_rx,
            );
            return Ok(tool_result(
                background_result(&info, crate::util::now_ms(), None),
                None,
            ));
        }

        // Past its timeout, a foreground command moves to the background (#63699).
        let limit = final_timeout.load(Ordering::SeqCst);
        let deadline = (limit > 0)
            .then(|| tokio::time::Instant::now() + std::time::Duration::from_millis(limit));
        let expired = || async move {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        // A user's stop arrives through `stop`; an interrupt (a server shutdown) cancels the job, which stops the
        // command and keeps it, output file included.
        let blocked = tokio::select! {
            result = ctx.host.job_block(&job.id, &ctx.session_id) => result,
            _ = expired() => match ctx.host.job_background(&job.id).await {
                Ok(Some(_)) => return Ok(self.timed_out(&ctx, &job.id, &info, limit, &final_timeout, settled_rx)),
                _ => Ok(None),
            },
            _ = stopped() => return Err(self.cancelled(&ctx, &info, &job.id).await),
            _ = ctx.cancel.cancelled() => return Err(self.interrupted(&ctx, &job.id, &info).await),
        };
        match blocked {
            Ok(Some(JobBlockResult::Backgrounded(_))) => {
                let _ = self.service.timeout(&info.id, 0);
                final_timeout.store(0, Ordering::SeqCst);
                spawn_notifier(
                    &ctx,
                    job.id.clone(),
                    info.id.clone(),
                    info.command.clone(),
                    settled_rx,
                );
                return Ok(tool_result(
                    background_result(&info, crate::util::now_ms(), None),
                    None,
                ));
            }
            Ok(Some(JobBlockResult::Finished(job_info))) if job_info.status == JobStatus::Error => {
                return Err(ToolError::with_cause(
                    leaf,
                    ErrorCause::Error(job_info.error.unwrap_or_else(|| "Command failed".into())),
                ));
            }
            Ok(Some(JobBlockResult::Finished(job_info)))
                if job_info.status == JobStatus::Cancelled =>
            {
                return Err(ToolError::with_cause(
                    leaf,
                    ErrorCause::Error("Command cancelled".into()),
                ));
            }
            _ => {}
        }
        let mut rx = settled_rx;
        let output = loop {
            if let Some(out) = rx.borrow().clone() {
                break out;
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Err(ToolError::with_cause(leaf, ErrorCause::Error("Command failed".into())));
                    }
                }
                // A host without a job registry returns from `job_block` at once; the stop and the timeout still
                // reach the call.
                _ = stopped() => return Err(self.cancelled(&ctx, &info, &job.id).await),
                _ = expired(), if deadline.is_some_and(|d| d > tokio::time::Instant::now()) => {
                    if let Ok(Some(_)) = ctx.host.job_background(&job.id).await {
                        return Ok(self.timed_out(&ctx, &job.id, &info, limit, &final_timeout, rx));
                    }
                }
                _ = ctx.cancel.cancelled() => return Err(self.interrupted(&ctx, &job.id, &info).await),
            }
        };
        Ok(tool_result(
            output,
            Some(final_timeout.load(Ordering::SeqCst)),
        ))
    }

    /// An interrupt (other than the user's stop) cancels the job, which stops the command, unless the server is
    /// handing its daemon over: then the command and its job keep running for the next server.
    pub(super) async fn interrupted(
        &self,
        ctx: &ToolContext,
        job_id: &str,
        info: &oc_schema::message::ShellInfo,
    ) -> ToolError {
        if !self.service.handoff_prepared() {
            let _ = ctx.host.job_cancel(job_id).await;
            let _ = self
                .service
                .stop(&info.id, oc_schema::message::ShellStatus::Killed);
        }
        ToolError::interrupted()
    }

    /// The call of a foreground command its timeout moved to the background: the command runs on without a limit
    /// and the session hears when it ends.
    pub(super) fn timed_out(
        &self,
        ctx: &ToolContext,
        job_id: &str,
        info: &oc_schema::message::ShellInfo,
        limit: u64,
        final_timeout: &AtomicU64,
        settled: tokio::sync::watch::Receiver<Option<ShellOutput>>,
    ) -> ToolResult {
        let _ = self.service.timeout(&info.id, 0);
        final_timeout.store(0, Ordering::SeqCst);
        spawn_notifier(
            ctx,
            job_id.to_string(),
            info.id.clone(),
            info.command.clone(),
            settled,
        );
        tool_result(
            background_result(info, crate::util::now_ms(), Some(limit)),
            None,
        )
    }
}
