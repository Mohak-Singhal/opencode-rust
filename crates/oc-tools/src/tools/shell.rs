//! `shell` (`core/src/tool/plugin/shell.ts`).

use crate::file_access;
use crate::file_access::Kind;
use crate::host::ShellInvocation;
use crate::shell::daemon::{Placement, ToolCall};
use crate::shell::result as shell_result;
use crate::shell::result::Output;
use crate::shell::service::ShellService;
use crate::shell::{parse, select};
use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult, decode, meta,
};
use async_trait::async_trait;
use oc_schema::ToolContent;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

mod description;
mod job;
mod output;
mod permission;
mod run;

use self::description::os_name;
pub use self::description::{
    BACKGROUND_INSTRUCTION, CODE_MODE_TIMEOUT_MS, DEFAULT_TIMEOUT_MS, INTERRUPT_WAIT,
    code_mode_definition, code_mode_definition_for, description, description_for,
};
pub use self::job::{ShellJob, background_tool_result, job, job_notice};
use self::job::{StopOnDrop, spawn_notifier};
pub use self::output::ShellOutput;
use self::output::{
    background_result, background_text, result_messages, tool_result, wall_time_seconds,
};
pub use self::permission::unverifiable_message;
use self::permission::{unanalyzable, working_directory};

#[derive(Deserialize)]
struct Input {
    command: String,
    workdir: Option<String>,
    timeout: Option<u64>,
    background: Option<bool>,
}

pub struct ShellTool {
    service: Arc<ShellService>,
}

impl ShellTool {
    pub fn new(service: Arc<ShellService>) -> Self {
        Self { service }
    }

    /// Compatible shell for this context (`ShellSelect.resolve({priority:"compat"})`).
    pub fn compatible_shell(ctx: &ToolContext) -> String {
        select::resolve(
            select::Priority::Compat,
            ctx.config.shell.as_deref(),
            Some(&ctx.global.bin),
        )
    }

    /// Stops the command of a call the user asked to stop, and fails the call with the output so far. The command
    /// stays observable, output file included (`cancelled`, 2.3.0).
    async fn cancelled(
        &self,
        ctx: &ToolContext,
        info: &oc_schema::message::ShellInfo,
        job_id: &str,
    ) -> ToolError {
        let _ = self
            .service
            .stop(&info.id, oc_schema::message::ShellStatus::Killed);
        // The stop escalates to SIGKILL on its own; the session does not wait for that to settle the call.
        let result = self
            .service
            .result_within(
                info,
                Some(INTERRUPT_WAIT),
                ctx.config.max_lines(),
                ctx.config.max_bytes(),
            )
            .await;
        // The stopped job settles from the same exit. Once the shell has actually ended, let the
        // job observe that terminal result before `job_cancel` releases it. Otherwise cancelling
        // the job fiber here races its natural settlement and reports `cancelled`, while upstream
        // reports this interrupted foreground shell job as `completed` with the captured output.
        if result.info.status != oc_schema::message::ShellStatus::Running {
            let _ = ctx.host.job_block(job_id, &ctx.session_id).await;
        }
        let _ = ctx.host.job_cancel(job_id).await;
        let stopped = shell_result::interrupted(&result);
        // The notice ends the message; renderers show what precedes it as the output, like a finished call's.
        ToolError::new(stopped.message).with_metadata(meta(vec![
            ("interrupted", json!(true)),
            (
                "truncated",
                json!(result.capture.as_ref().is_some_and(|c| c.truncated)),
            ),
            ("shellID", json!(info.id)),
            ("notice", json!(stopped.notice)),
        ]))
    }

    async fn prepare(
        &self,
        invocation: &mut ShellInvocation,
        ctx: &ToolContext,
        leaf: &str,
    ) -> Result<u64, ToolError> {
        let target = file_access::resolve(ctx, &invocation.cwd, Some(Kind::Directory));
        invocation.cwd = target.absolute.to_string_lossy().into_owned();
        let timeout = invocation.timeout;
        let parsed = match parse::scan(
            &invocation.command,
            &invocation.shell,
            &invocation.cwd,
            &ctx.global.home,
        ) {
            Ok(parsed) => parsed,
            Err(opaque) => {
                unanalyzable(ctx, &invocation.command, &opaque, leaf).await?;
                return working_directory(&target.absolute)
                    .map(|()| timeout)
                    .map_err(|message| ToolError::with_cause(leaf, ErrorCause::Error(message)));
            }
        };
        let directories: Vec<_> = parsed
            .directories
            .iter()
            .map(|dir| {
                let absolute = file_access::resolve_path(&target.absolute, dir, &ctx.global.home);
                file_access::resolve(ctx, &absolute.to_string_lossy(), Some(Kind::Directory))
            })
            .collect();
        let mut targets = vec![&target];
        targets.extend(directories.iter());
        file_access::authorize_external(ctx, &targets, None)
            .await
            .map_err(super::perm(leaf))?;
        if !parsed.commands.is_empty() {
            super::assert(
                ctx,
                "shell",
                parsed.commands.iter().map(|c| c.resource.clone()).collect(),
                Some(parsed.commands.iter().map(|c| c.save.clone()).collect()),
                None,
            )
            .await
            .map_err(super::perm(leaf))?;
        }
        working_directory(&target.absolute)
            .map_err(|message| ToolError::with_cause(leaf, ErrorCause::Error(message)))?;
        Ok(timeout)
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, ctx: &DefinitionContext) -> ToolDefinition {
        let shell = ctx.shell.as_deref().map(select::name);
        super::definition(
            "shell",
            description(shell.as_deref()),
            include_str!("../../schemas/shell.json"),
        )
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        // Listens for the user's stop for the whole call, starting before the command does, so a stop always reaches
        // this tool instead of interrupting it, even while the command starts.
        let listener = ctx.stop.listen();
        let stopped = || {
            let listener = listener.as_ref();
            async move {
                match listener {
                    Some(listener) => listener.stopped().await,
                    None => std::future::pending().await,
                }
            }
        };
        let leaf = format!("Unable to execute command: {}", input.command);
        let background = input.background == Some(true);
        // A foreground timeout of 0 falls back to the default, so a call can't block until the command exits.
        let timeout = if background {
            input.timeout.unwrap_or(0)
        } else {
            input
                .timeout
                .filter(|t| *t > 0)
                .unwrap_or(DEFAULT_TIMEOUT_MS)
        };
        let mut invocation = self.build_invocation(&input, &ctx, timeout, &leaf).await?;
        // Asking for permission can take a while; a stop then ends the call before any command starts.
        let final_timeout = tokio::select! {
            biased;
            _ = stopped() => return Err(ToolError::new("Command interrupted by the user before it started.")),
            prepared = self.prepare(&mut invocation, &ctx, &leaf) => prepared?,
        };
        // Only session-driven calls can move a foreground timeout to a background job. An automation has no model
        // waiting for a later notification, so keep the shell's timeout active and fail the Code Mode call instead.
        let timeout_backgrounds = !background && ctx.automation_id.is_none();
        if timeout_backgrounds {
            invocation.timeout = 0;
        }

        let placement = Placement {
            project_id: ctx.project_id.clone(),
            directory: ctx.directory.to_string_lossy().into_owned(),
            workspace_id: ctx.workspace_id.clone(),
            tool_call: Some(ToolCall {
                session_id: ctx.session_id.clone(),
                assistant_message_id: ctx.message_id.clone(),
                call_id: ctx.call_id.clone(),
            }),
            waited: !background,
        };
        let mut metadata = meta(vec![("sessionID", json!(ctx.session_id))]);
        // Direct calls have a transcript row; nested Code Mode calls use a different ID.
        if !ctx.codemode {
            metadata.insert("callID".into(), json!(ctx.call_id));
        }
        let info = self
            .service
            .create(&invocation, metadata, &placement)
            .await
            .map_err(|m| ToolError::with_cause(leaf.clone(), ErrorCause::Error(m)))?;
        ctx.progress(meta(vec![("shellID", json!(info.id))]));
        // Settled or not, the call ends here unless it is dropped (interrupted) first.
        let mut interrupted = StopOnDrop {
            service: self.service.clone(),
            id: info.id.clone(),
            armed: true,
            job: None,
        };
        if ctx.automation_id.is_some() {
            return self
                .automation_result(&ctx, info, final_timeout, leaf, &mut interrupted)
                .await;
        }
        let ended = self
            .started(
                info,
                background,
                final_timeout,
                leaf,
                listener.as_ref(),
                &mut interrupted,
                ctx,
            )
            .await;
        interrupted.armed = false;
        ended
    }
}

#[cfg(test)]
mod tests;
