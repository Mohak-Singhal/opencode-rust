//! The local tool runner: executing registry tools, Code Mode calls and program execution for a step.

use super::super::Engine;
use super::hooks::{CoreHooks, PlanHooks};
use crate::step;
use crate::step::{ToolCall, ToolRun, ToolRunner};
use async_trait::async_trait;
use oc_schema::types::{Metadata, SessionError, SessionInfo};
use oc_tools::Snapshot;
use oc_tools::tool::{ToolConfig, ToolContext, ToolErrorKind};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(in super::super) struct LocalTools {
    pub(in super::super) engine: Arc<Engine>,
    /// Plugin location key.
    pub(in super::super) key: String,
    /// Advertised tool name → registered name (session hooks may rename or remove tools).
    pub(in super::super) advertised: HashMap<String, String>,
    pub(in super::super) snapshot: Snapshot,
    pub(in super::super) config: Arc<ToolConfig>,
    pub(in super::super) session: SessionInfo,
    pub(in super::super) agent: String,
    pub(in super::super) message_id: String,
    pub(in super::super) project: crate::project::Resolved,
    pub(in super::super) skills: Arc<Vec<oc_tools::host::SkillInfo>>,
    pub(in super::super) mcp_skill_entries:
        Arc<parking_lot::RwLock<HashMap<String, oc_mcp::skills::McpSkill>>>,
    pub(in super::super) mcp: Arc<oc_mcp::manager::McpManager>,
    /// `experimental.full_codemode` at the session's location: slow `execute` calls move to the background.
    pub(in super::super) full_codemode: bool,
    pub(in super::super) opencode_api_enabled: bool,
    pub(in super::super) env_secret_project: Option<String>,
}

impl LocalTools {
    /// Reattach a detached Code Mode job after a planned process handoff. The saved job ID is also the REPL
    /// continuation key, so the execute call is replayed with that same ID.
    pub(crate) async fn resume_codemode_job(
        &self,
        job_id: String,
        call_id: String,
        message_id: String,
        code: String,
        notification_id: String,
    ) -> Result<oc_tools::ToolResult, oc_tools::ToolError> {
        let progress: step::Progress = Arc::new(|_| {});
        let cancel = CancellationToken::new();
        let host = self.host(Some(job_id.clone()));
        let ctx = self.tool_context(&call_id, progress, cancel, oc_tools::Stop::none(), host);
        let hooks: Arc<dyn oc_tools::registry::ExecuteHooks> = self.core_hooks();
        let mut ctx = ctx;
        ctx.message_id = message_id;
        let input = serde_json::json!({"code": code, "background": true});
        self.run_execute_program(
            "execute".into(),
            input,
            ctx,
            &hooks,
            self.job_output(),
            Some(job_id),
            Some(notification_id),
        )
        .await
    }

    pub(super) fn host(&self, blocking_parent: Option<String>) -> Arc<dyn oc_tools::ToolHost> {
        Arc::new(crate::host::CoreHost {
            app: self.engine.app.clone(),
            skills: self.skills.clone(),
            mcp_skill_entries: self.mcp_skill_entries.clone(),
            mcp: Some(self.mcp.clone()),
            location: Some(self.key.clone()),
            engine: Some(Arc::downgrade(&self.engine)),
            blocking_parent,
            opencode_api_enabled: self.opencode_api_enabled,
            env_secret_project: self.env_secret_project.clone(),
        })
    }
}

#[async_trait]
impl ToolRunner for LocalTools {
    async fn run(
        &self,
        call: ToolCall,
        progress: step::Progress,
        cancel: CancellationToken,
        stop: oc_tools::Stop,
    ) -> ToolRun {
        // A tool call can arrive during a reload; its permission check reads the session's agent.
        self.engine.app.plugins.await_activation(&self.key).await;
        let host = self.host(None);
        let ctx = self.tool_context(&call.id, progress, cancel, stop, host);
        let output = self.job_output();
        let core_hooks = self.core_hooks();
        let hooks: Arc<dyn oc_tools::registry::ExecuteHooks> = core_hooks.clone();
        // `Snapshot.execute` (core/src/tool.ts): before hook, availability for this request, then the tool.
        let (mut name, mut input) = (call.name.clone(), call.input);
        let misplaced = core_hooks.misplaced(&name);
        // A Code Mode tool called by its path is repaired against that tool's schema (an alias is renamed, then
        // repaired, in the before hook).
        if let Some(note) = misplaced.as_ref().filter(|note| !note.aliased) {
            self.snapshot.repair_input(&note.tool, &mut input);
        }
        let mut terminal_candidate = false;
        let result = match hooks.before(&mut name, &mut input, &ctx).await {
            Err(e) => Err(e),
            Ok(()) => {
                if let Some(note) = misplaced
                    && input.is_object()
                {
                    core_hooks.notes.lock().insert(ctx.call_id.clone(), note);
                }
                let (result, terminal) = self
                    .execute_available(name, input, ctx, &hooks, &core_hooks, output.clone())
                    .await;
                terminal_candidate = terminal;
                result
            }
        };
        tool_run_of(result, terminal_candidate, &output)
    }
}

impl LocalTools {
    /// The context a call runs with.
    fn tool_context(
        &self,
        call_id: &str,
        progress: step::Progress,
        cancel: CancellationToken,
        stop: oc_tools::Stop,
        host: Arc<dyn oc_tools::ToolHost>,
    ) -> ToolContext {
        ToolContext {
            codemode: false,
            automation_id: None,
            session_id: self.session.id.clone(),
            message_id: self.message_id.clone(),
            call_id: call_id.to_string(),
            agent: self.agent.clone(),
            directory: PathBuf::from(&self.session.location.directory),
            worktree: self.project.canonical.clone(),
            project_id: self.session.project_id.clone(),
            workspace_id: self.session.location.workspace_id.clone(),
            global: self.engine.app.global.clone(),
            cancel,
            stop,
            progress: Arc::new(move |m: Metadata| progress(m)),
            config: self.config.clone(),
            host,
        }
    }

    /// The output truncation limits and the directory that keeps the full output.
    fn job_output(&self) -> crate::codemode_job::Output {
        let (max_lines, max_bytes) = (
            self.config.tool_output_max_lines.unwrap_or(2000),
            self.config.tool_output_max_bytes.unwrap_or(51200),
        );
        crate::codemode_job::Output {
            max_lines,
            max_bytes,
            data: self.engine.app.global.data.clone(),
        }
    }

    fn core_hooks(&self) -> Arc<CoreHooks> {
        Arc::new(CoreHooks {
            snapshot: self.snapshot.clone(),
            repair: self
                .engine
                .app
                .plugins
                .builtin_enabled(&self.key, oc_tools::repair::PLUGIN_ID),
            plan: (self.agent == "plan").then(|| PlanHooks {
                dir: crate::agent::plan_dir(&self.engine.app.global.home)
                    .display()
                    .to_string(),
            }),
            plugins: self.engine.app.plugins.clone(),
            key: self.key.clone(),
            notes: Default::default(),
            in_program: Default::default(),
        })
    }

    /// Runs the call if the request advertised it (or it is a Code Mode tool). Returns the result and whether the
    /// call was the terminal output tool.
    async fn execute_available(
        &self,
        name: String,
        input: serde_json::Value,
        ctx: ToolContext,
        hooks: &Arc<dyn oc_tools::registry::ExecuteHooks>,
        core_hooks: &CoreHooks,
        output: crate::codemode_job::Output,
    ) -> (Result<oc_tools::ToolResult, oc_tools::ToolError>, bool) {
        let execute_enabled = self.snapshot.execute_enabled;
        // A top-level call to a name that is not a direct tool, when the
        // request offered `execute`, will run as a Code Mode call: the
        // `execute.before` hooks see `codemode: true`, so input repair
        // checks the call against the Code Mode tool's schema (2.5.1
        // `initialCodemode`).
        let mut ctx = ctx;
        ctx.codemode = execute_enabled
            && name != oc_codemode::execute_tool::NAME
            && self.snapshot.direct_tool(&name).is_none()
            && self
                .advertised
                .values()
                .any(|n| n == oc_codemode::execute_tool::NAME);
        let requested = self.advertised.get(&name).cloned();
        let known = self.snapshot.direct_tool(&name).is_some()
            || (execute_enabled && name == oc_codemode::execute_tool::NAME);
        if requested.is_none() && known {
            return (
                Err(oc_tools::ToolError::new(format!(
                    "Tool is not available for this request: {name}"
                ))),
                false,
            );
        }
        let real = requested.unwrap_or(name);
        let terminal_candidate = real == crate::codemode_agents::OUTPUT_TOOL;
        // A tool this request only offers inside Code Mode, called by the model at the top level or renamed
        // there by a plugin, runs as a Code Mode call when the request offered execute (2.4.1, #65494).
        let found = (execute_enabled
            && real != oc_codemode::execute_tool::NAME
            && self.snapshot.direct_tool(&real).is_none()
            && self
                .advertised
                .values()
                .any(|n| n == oc_codemode::execute_tool::NAME))
        .then(|| crate::codemode::find(&self.snapshot, &real))
        .flatten();
        let result = if let Some((id, tool)) = found {
            core_hooks.in_program.lock().insert(ctx.call_id.clone());
            self.run_as_code_mode_call(id, tool, input, ctx, hooks, output)
                .await
        } else if real == oc_codemode::execute_tool::NAME && execute_enabled {
            self.run_execute_program(real, input, ctx, hooks, output, None, None)
                .await
        } else if let Some(tool) = self.snapshot.direct_tool(&real) {
            oc_tools::registry::execute_tool(tool.as_ref(), &real, input, ctx, hooks.as_ref()).await
        } else {
            Err(oc_tools::ToolError::new(format!(
                "No tool named \"{real}\" is currently available. Please use a tool from the available tool list."
            )))
        };
        (result, terminal_candidate)
    }

    /// A tool this request only offers inside Code Mode, run at the top level as a Code Mode call.
    async fn run_as_code_mode_call(
        &self,
        id: String,
        tool: Arc<dyn oc_tools::Tool>,
        input: serde_json::Value,
        mut ctx: ToolContext,
        hooks: &Arc<dyn oc_tools::registry::ExecuteHooks>,
        output: crate::codemode_job::Output,
    ) -> Result<oc_tools::ToolResult, oc_tools::ToolError> {
        ctx.codemode = true;
        if !self.full_codemode {
            return oc_tools::registry::execute_tool(
                tool.as_ref(),
                &id,
                input,
                ctx,
                hooks.as_ref(),
            )
            .await;
        }
        // Like an execute program, it moves to the background when it runs long.
        let job = crate::codemode_job::id();
        ctx.host = self.host(Some(job.clone()));
        let hooks = hooks.clone();
        let execute: crate::codemode_job::Execute = Box::new(move |ctx| {
            Box::pin(async move {
                oc_tools::registry::execute_tool(tool.as_ref(), &id, input, ctx, hooks.as_ref())
                    .await
            })
        });
        crate::codemode_job::run(
            self.engine.app.clone(),
            job,
            ctx,
            output,
            execute,
            Default::default(),
        )
        .await
    }

    /// The `execute` tool: a Code Mode program, moved to the background when it runs long (full Code Mode).
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    async fn run_execute_program(
        &self,
        real: String,
        input: serde_json::Value,
        mut ctx: ToolContext,
        hooks: &Arc<dyn oc_tools::registry::ExecuteHooks>,
        output: crate::codemode_job::Output,
        resumed_job_id: Option<String>,
        notification_id: Option<String>,
    ) -> Result<oc_tools::ToolResult, oc_tools::ToolError> {
        let make_tool = |job_id: Option<String>| crate::codemode::ExecuteTool {
            snapshot: self.snapshot.clone(),
            hooks: hooks.clone(),
            full: self.full_codemode,
            repl: self.full_codemode && self.config.codemode_repl,
            env: Some(crate::codemode::ExecuteEnv {
                repl: self.engine.repl.clone(),
                subagent: self.session.parent_id.is_some(),
                full: self.full_codemode,
                job_id,
            }),
        };
        if !self.full_codemode {
            let tool = make_tool(None);
            return oc_tools::registry::execute_tool(&tool, &real, input, ctx, hooks.as_ref())
                .await;
        }
        // `CodeModeJob.Current`: only a session drain hands a slow script to the background.
        let options = crate::codemode_job::Options {
            timeout_ms: input
                .get("timeout")
                .and_then(serde_json::Value::as_u64)
                .filter(|ms| *ms > 0),
            background: input
                .get("background")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            notification_id,
            repl: Some(self.engine.repl.clone()),
        };
        let id = resumed_job_id.unwrap_or_else(crate::codemode_job::id);
        let tool = make_tool(Some(id.clone()));
        ctx.host = self.host(Some(id.clone()));
        let hooks = hooks.clone();
        let execute: crate::codemode_job::Execute = Box::new(move |ctx| {
            Box::pin(async move {
                oc_tools::registry::execute_tool(&tool, &real, input, ctx, hooks.as_ref()).await
            })
        });
        crate::codemode_job::run(self.engine.app.clone(), id, ctx, output, execute, options).await
    }
}

/// Truncates a call's output and maps its error kind to the step's `ToolRun`.
fn tool_run_of(
    result: Result<oc_tools::ToolResult, oc_tools::ToolError>,
    terminal_candidate: bool,
    output: &crate::codemode_job::Output,
) -> ToolRun {
    match result {
        Ok(result) => {
            let result = oc_tools::tool_output::truncate(
                result,
                output.max_lines,
                output.max_bytes,
                &output.data,
            );
            ToolRun::Ok {
                content: result.content,
                metadata: result.metadata,
                terminal: terminal_candidate,
            }
        }
        Err(e) => match e.kind {
            ToolErrorKind::Failure => {
                let s = e.to_session_error();
                ToolRun::Failed {
                    error: SessionError::new(s.kind, s.message),
                    metadata: e.metadata.clone().map(|m| *m),
                }
            }
            ToolErrorKind::Declined | ToolErrorKind::LocationClosed => {
                ToolRun::Declined { question: None }
            }
            ToolErrorKind::QuestionDismissed => ToolRun::Declined {
                question: Some(e.message.clone()),
            },
            ToolErrorKind::Interrupted => ToolRun::Interrupted,
        },
    }
}

/// `tool.list` for plugins: the location's tool domain after every transform.
pub(in super::super) struct RunnerTools(pub(in super::super) std::sync::Weak<Engine>);

impl crate::plugins::ToolSource for RunnerTools {
    fn tool_value(
        &self,
        key: String,
    ) -> futures::future::BoxFuture<'static, Option<serde_json::Value>> {
        let engine = self.0.upgrade();
        Box::pin(async move {
            let engine = engine?;
            let location = engine.location(&key).await.ok()?;
            let mcp = engine.mcp(&location).await;
            let registry = engine
                .artifact_registry(&location, engine.base_registry(&location, &mcp).await)
                .await;
            let registry = engine.app.plugins.tools(&key, registry).await;
            let registry = engine.post_registry(&key, registry);
            Some(crate::plugins::tool_value(&registry))
        })
    }
}
