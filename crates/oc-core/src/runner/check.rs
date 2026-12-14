//! Automation check environments and the runner execution/tool adapters.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use oc_schema::event::{InterruptReason, SessionEvent};
use oc_schema::types::{Metadata, SessionError, SessionInfo};
use oc_tools::tool::{ToolConfig, ToolContext, ToolErrorKind};
use oc_tools::{Registry, Snapshot};
use tokio_util::sync::CancellationToken;

use super::Engine;
use crate::agent::Agent;
use crate::coordinator::{DrainError, Driver, Exit, Reason};
use crate::inbox::Scope;
use crate::location::Location;
use crate::step;
use crate::step::{ToolCall, ToolRun, ToolRunner};

/// What an automation's work needs from a location (`automation.ts` runs it under `instances.provide` or
/// `inDirectory`).
pub struct CheckEnv {
    pub location: Arc<Location>,
    /// The location's agents (`Agent.Service`).
    pub agents: crate::agent::Agents,
    /// The session's agent id (as selected; may name a missing agent).
    pub agent_id: String,
    pub agent: Option<Agent>,
    /// The location's registered tools (`Tool.list()`).
    pub registry: Registry,
    pub mcp: Arc<oc_mcp::manager::McpManager>,
    pub home: PathBuf,
    pub bin: PathBuf,
    /// Configured `shell`.
    pub shell: Option<String>,
    pub(super) config: Arc<ToolConfig>,
}

impl CheckEnv {
    /// `mcpTools.flush`: give servers still connecting up to 2 s from when they began, then list what is connected.
    pub async fn flush_mcp(&self) {
        self.mcp.flush().await;
    }
}

impl Engine {
    /// The location services an automation's work for `session` runs with in `directory`: plugins activated, the
    /// session's agent and the registered tools.
    pub async fn check_env(
        &self,
        session: &SessionInfo,
        directory: &str,
    ) -> anyhow::Result<CheckEnv> {
        let location = self.location(directory).await?;
        self.app.plugins.await_activation(&location.key).await;
        let agents = self
            .app
            .plugins
            .agents(&location, &self.app.global.home)
            .await;
        *self.app.agents.write() = agents.clone();
        let agent = agents.select(session.agent.as_deref()).cloned();
        let agent_id = agent
            .as_ref()
            .map(|a| a.id.clone())
            .or_else(|| session.agent.clone())
            .unwrap_or_else(|| crate::agent::DEFAULT_ID.to_string());
        let mcp = self.mcp(&location).await;
        let registry = self
            .artifact_registry(&location, self.base_registry(&location, &mcp).await)
            .await;
        let registry = self.post_registry(
            &location.key,
            self.app.plugins.tools(&location.key, registry).await,
        );
        let entries = &location.entries;
        let tool_output = oc_config::fold::tool_output(entries);
        let config = ToolConfig {
            tool_output_max_lines: tool_output.and_then(|t| t.max_lines).map(|v| v as usize),
            tool_output_max_bytes: tool_output.and_then(|t| t.max_bytes).map(|v| v as usize),
            subagent_depth: Some(oc_config::fold::subagent_depth(entries)),
            shell: oc_config::fold::shell(entries).map(str::to_string),
            codemode_agents: oc_config::flag::enabled(entries, "codemode_agents"),
            instructions_claude: oc_config::discovery::instructions_claude(),
            ..Default::default()
        };
        Ok(CheckEnv {
            shell: config.shell.clone(),
            config: Arc::new(config),
            location,
            agents,
            agent_id,
            agent,
            registry,
            mcp,
            home: self.app.global.home.clone(),
            bin: self.app.global.bin.clone(),
        })
    }

    /// `Tool.check`: runs a Code Mode program with no model step over only the Code Mode tools named in `paths`
    /// (still subject to whole-tool permission filtering and each tool's own permissions), with no `fetch`. Nested
    /// calls get the ids `call_<messageID>_<n>`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_check(
        &self,
        env: &CheckEnv,
        session: &SessionInfo,
        agent: &str,
        message_id: &str,
        automation_id: Option<&str>,
        code: &str,
        paths: &[String],
        bindings: Vec<(String, serde_json::Value)>,
        permissions: &[oc_schema::types::PermissionRule],
        limits: oc_codemode::codemode::ExecutionLimits,
    ) -> oc_codemode::codemode::ExecResult {
        use oc_tools::registry::wholly_disabled;
        if wholly_disabled("execute", permissions) {
            return oc_codemode::codemode::ExecResult::Failure {
                error: oc_codemode::interp::errors::Diagnostic::new(
                    oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                    "Code Mode is disabled for this agent",
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            };
        }
        let tools: Vec<(String, Arc<dyn oc_tools::Tool>)> = env
            .registry
            .list()
            .into_iter()
            .filter(|(name, tool)| {
                tool.options().codemode
                    && paths
                        .iter()
                        .any(|p| *p == crate::codemode::qualified_name(tool.as_ref()))
                    && !wholly_disabled(
                        &tool.options().permission.unwrap_or_else(|| name.clone()),
                        permissions,
                    )
            })
            .collect();
        let snapshot = Snapshot {
            direct: Vec::new(),
            codemode: tools,
            namespaces: env.registry.namespaces().to_vec(),
            execute_enabled: true,
            registered: env.registry.list(),
        };
        let host: Arc<dyn oc_tools::ToolHost> = Arc::new(crate::host::CoreHost {
            app: self.app.clone(),
            skills: Arc::new(Vec::new()),
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            mcp: Some(env.mcp.clone()),
            location: Some(env.location.key.clone()),
            engine: Some(self.me.clone()),
            blocking_parent: None,
            opencode_api_enabled: oc_config::flag::enabled(&env.location.entries, "opencode_api"),
        });
        let ctx = ToolContext {
            codemode: false,
            automation_id: automation_id.map(str::to_string),
            session_id: session.id.clone(),
            message_id: message_id.to_string(),
            call_id: String::new(),
            agent: agent.to_string(),
            directory: env.location.directory.clone(),
            worktree: env.location.project.canonical.clone(),
            project_id: session.project_id.clone(),
            workspace_id: session.location.workspace_id.clone(),
            global: self.app.global.clone(),
            cancel: CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: env.config.clone(),
            host,
        };
        let hooks: Arc<dyn oc_tools::registry::ExecuteHooks> = Arc::new(CoreHooks {
            snapshot: snapshot.clone(),
            repair: self
                .app
                .plugins
                .builtin_enabled(&env.location.key, oc_tools::repair::PLUGIN_ID),
            plan: (agent == "plan").then(|| PlanHooks {
                dir: crate::agent::plan_dir(&self.app.global.home)
                    .display()
                    .to_string(),
            }),
            plugins: self.app.plugins.clone(),
            key: env.location.key.clone(),
            notes: Default::default(),
            in_program: Default::default(),
        });
        crate::codemode::check(&snapshot, code, bindings, limits, ctx, hooks).await
    }
}

pub(super) struct LocalTools {
    pub(super) engine: Arc<Engine>,
    /// Plugin location key.
    pub(super) key: String,
    /// Advertised tool name → registered name (session hooks may rename or remove tools).
    pub(super) advertised: HashMap<String, String>,
    pub(super) snapshot: Snapshot,
    pub(super) config: Arc<ToolConfig>,
    pub(super) session: SessionInfo,
    pub(super) agent: String,
    pub(super) message_id: String,
    pub(super) project: crate::project::Resolved,
    pub(super) skills: Arc<Vec<oc_tools::host::SkillInfo>>,
    pub(super) mcp_skill_entries:
        Arc<parking_lot::RwLock<HashMap<String, oc_mcp::skills::McpSkill>>>,
    pub(super) mcp: Arc<oc_mcp::manager::McpManager>,
    /// `experimental.full_codemode` at the session's location: slow `execute` calls move to the background.
    pub(super) full_codemode: bool,
    pub(super) opencode_api_enabled: bool,
}

impl LocalTools {
    fn host(&self, blocking_parent: Option<String>) -> Arc<dyn oc_tools::ToolHost> {
        Arc::new(crate::host::CoreHost {
            app: self.engine.app.clone(),
            skills: self.skills.clone(),
            mcp_skill_entries: self.mcp_skill_entries.clone(),
            mcp: Some(self.mcp.clone()),
            location: Some(self.key.clone()),
            engine: Some(Arc::downgrade(&self.engine)),
            blocking_parent,
            opencode_api_enabled: self.opencode_api_enabled,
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
        let ctx = ToolContext {
            codemode: false,
            automation_id: None,
            session_id: self.session.id.clone(),
            message_id: self.message_id.clone(),
            call_id: call.id.clone(),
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
        };
        let data = self.engine.app.global.data.clone();
        let (max_lines, max_bytes) = (
            self.config.tool_output_max_lines.unwrap_or(2000),
            self.config.tool_output_max_bytes.unwrap_or(51200),
        );
        let core_hooks = Arc::new(CoreHooks {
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
        });
        let hooks: Arc<dyn oc_tools::registry::ExecuteHooks> = core_hooks.clone();
        // `Snapshot.execute` (core/src/tool.ts): before hook, availability for this request, then the tool.
        let (mut name, mut input) = (call.name.clone(), call.input);
        let execute_enabled = self.snapshot.execute_enabled;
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
                let requested = self.advertised.get(&name).cloned();
                let known = self.snapshot.direct_tool(&name).is_some()
                    || (execute_enabled && name == oc_codemode::execute_tool::NAME);
                if requested.is_none() && known {
                    Err(oc_tools::ToolError::new(format!(
                        "Tool is not available for this request: {name}"
                    )))
                } else {
                    let real = requested.unwrap_or(name);
                    terminal_candidate = real == crate::codemode_agents::OUTPUT_TOOL;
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
                    if let Some((id, tool)) = found {
                        core_hooks.in_program.lock().insert(ctx.call_id.clone());
                        let mut ctx = ctx;
                        ctx.codemode = true;
                        if self.full_codemode {
                            // Like an execute program, it moves to the background when it runs long.
                            let job = crate::codemode_job::id();
                            let mut ctx = ctx;
                            ctx.host = self.host(Some(job.clone()));
                            let output = crate::codemode_job::Output {
                                max_lines,
                                max_bytes,
                                data: data.clone(),
                            };
                            let hooks = hooks.clone();
                            let execute: crate::codemode_job::Execute = Box::new(move |ctx| {
                                Box::pin(async move {
                                    oc_tools::registry::execute_tool(
                                        tool.as_ref(),
                                        &id,
                                        input,
                                        ctx,
                                        hooks.as_ref(),
                                    )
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
                        } else {
                            oc_tools::registry::execute_tool(
                                tool.as_ref(),
                                &id,
                                input,
                                ctx,
                                hooks.as_ref(),
                            )
                            .await
                        }
                    } else if real == oc_codemode::execute_tool::NAME && execute_enabled {
                        let tool = crate::codemode::ExecuteTool {
                            snapshot: self.snapshot.clone(),
                            hooks: hooks.clone(),
                            full: self.full_codemode,
                            repl: self.full_codemode && self.config.codemode_repl,
                            env: Some(crate::codemode::ExecuteEnv {
                                repl: self.engine.repl.clone(),
                                subagent: self.session.parent_id.is_some(),
                            }),
                        };
                        if self.full_codemode {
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
                                repl: Some(self.engine.repl.clone()),
                            };
                            let id = crate::codemode_job::id();
                            let mut ctx = ctx;
                            ctx.host = self.host(Some(id.clone()));
                            let output = crate::codemode_job::Output {
                                max_lines,
                                max_bytes,
                                data: data.clone(),
                            };
                            let hooks = hooks.clone();
                            let execute: crate::codemode_job::Execute = Box::new(move |ctx| {
                                Box::pin(async move {
                                    oc_tools::registry::execute_tool(
                                        &tool,
                                        &real,
                                        input,
                                        ctx,
                                        hooks.as_ref(),
                                    )
                                    .await
                                })
                            });
                            crate::codemode_job::run(
                                self.engine.app.clone(),
                                id,
                                ctx,
                                output,
                                execute,
                                options,
                            )
                            .await
                        } else {
                            oc_tools::registry::execute_tool(
                                &tool,
                                &real,
                                input,
                                ctx,
                                hooks.as_ref(),
                            )
                            .await
                        }
                    } else if let Some(tool) = self.snapshot.direct_tool(&real) {
                        oc_tools::registry::execute_tool(
                            tool.as_ref(),
                            &real,
                            input,
                            ctx,
                            hooks.as_ref(),
                        )
                        .await
                    } else {
                        Err(oc_tools::ToolError::new(format!(
                            "No tool named \"{real}\" is currently available. Please use a tool from the available tool list."
                        )))
                    }
                }
            }
        };
        match result {
            Ok(result) => {
                let result = oc_tools::tool_output::truncate(result, max_lines, max_bytes, &data);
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
}

/// `tool.list` for plugins: the location's tool domain after every transform.
pub(super) struct RunnerTools(pub(super) std::sync::Weak<Engine>);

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

pub(super) struct GitSnapshots(pub(super) Arc<oc_git::Snapshots>);

#[async_trait]
impl step::Snapshotter for GitSnapshots {
    async fn capture(&self) -> Option<String> {
        self.0.capture().await.map(|t| t.0)
    }
    async fn files(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.0
            .files(&oc_git::TreeId(from.into()), &oc_git::TreeId(to.into()))
            .await
            .ok()
    }
}

/// `tool.execute.before/after`: the native internal hooks in their upstream order (input repair and
/// the tools' own rewrites before, the plan agent after), then the plugin callbacks.
struct CoreHooks {
    /// The request's tools: the repair schemas and the tool-owned `execute.before` rewrites
    /// ([`oc_tools::Tool::prepare_input`], e.g. subagent's).
    pub(super) snapshot: Snapshot,
    /// `opencode.tool.input.repair` (the first internal plugin) runs: the location did not remove it.
    pub(super) repair: bool,
    pub(super) plan: Option<PlanHooks>,
    pub(super) plugins: Arc<crate::plugins::Plugins>,
    pub(super) key: String,
    /// The repair plugin's notes for calls that ran under another tool or inside Code Mode, by call id.
    pub(super) notes: parking_lot::Mutex<HashMap<String, Misplaced>>,
    /// Top-level calls that ran as Code Mode calls.
    pub(super) in_program: parking_lot::Mutex<std::collections::HashSet<String>>,
}

/// A top-level call to a name that is not one of the request's direct tools but resolves to a registered tool
/// (`plugin/tool-input-repair.ts` `notes`, 2.4.1 #65494): another harness's name for it, or a Code Mode tool's path
/// or registry ID.
struct Misplaced {
    /// The name the model called.
    pub(super) called: String,
    /// The registered tool's ID.
    pub(super) tool: String,
    /// The expression a program calls the tool by.
    pub(super) expression: String,
    pub(super) aliased: bool,
}

impl Misplaced {
    /// The `<tool-repair>` note, or `None` for a call to a tool's own name that ran as a direct call.
    fn note(&self, in_program: bool) -> Option<String> {
        let text = if !in_program {
            if !self.aliased {
                return None;
            }
            format!(
                "There is no \"{}\" tool, so this ran as \"{}\". Call \"{}\" next time.",
                self.called, self.tool, self.tool
            )
        } else if self.aliased {
            format!(
                "There is no \"{}\" tool, so this ran inside execute as {}(input). Call it there next time.",
                self.called, self.expression
            )
        } else {
            format!(
                "{} is a Code Mode tool, so this ran inside execute as {}(input). Call it there next time.",
                self.called, self.expression
            )
        };
        Some(format!("<tool-repair>\n{text}\n</tool-repair>"))
    }
}

impl CoreHooks {
    /// The `info` the `tool.execute.*` hooks get (2.4.1): the registration of the tool `name` runs as, a direct tool
    /// for a top-level call or a Code Mode tool for a program's, or the `execute` tool's; none for an unknown name.
    fn info(&self, name: &str) -> Option<serde_json::Value> {
        if name == oc_codemode::execute_tool::NAME {
            let tool = crate::codemode::ExecuteTool::new(
                self.snapshot.clone(),
                Arc::new(oc_tools::registry::NoHooks),
                false,
            );
            return Some(crate::plugins::tool_json(name, &tool));
        }
        let tool = self
            .snapshot
            .direct_tool(name)
            .or_else(|| self.snapshot.codemode_tool(name))?;
        Some(crate::plugins::tool_json(name, tool.as_ref()))
    }

    /// What the repair plugin's `execute.before` notes for a top-level call to `name`: the registered tool it is
    /// another harness's name for, or the registered tool with that ID or Code Mode path.
    fn misplaced(&self, name: &str) -> Option<Misplaced> {
        if !self.repair
            || name == oc_codemode::execute_tool::NAME
            || self.snapshot.direct_tool(name).is_some()
        {
            return None;
        }
        let aliased = self.snapshot.alias(name);
        let (id, tool) = self
            .snapshot
            .registered
            .iter()
            .find(|(id, tool)| match aliased {
                Some(target) => id == target,
                None => id == name || crate::codemode::qualified_name(tool.as_ref()) == name,
            })?;
        Some(Misplaced {
            called: name.to_string(),
            tool: id.clone(),
            expression: oc_codemode::tool_runtime::tool_expression(
                &crate::codemode::qualified_name(tool.as_ref()),
            ),
            aliased: aliased.is_some(),
        })
    }
}

#[async_trait]
impl oc_tools::registry::ExecuteHooks for CoreHooks {
    async fn before(
        &self,
        tool: &mut String,
        input: &mut serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<(), oc_tools::ToolError> {
        if self.repair {
            if let Some(target) = self.snapshot.alias(tool) {
                *tool = target.to_string();
            }
            self.snapshot.repair_input(tool, input);
        }
        if let Some(found) = self.snapshot.direct_tool(tool) {
            *input = found.prepare_input(std::mem::take(input));
        }
        if !self
            .plugins
            .has_hook(&self.key, "tool.execute.before", None)
        {
            return Ok(());
        }
        let mut event = serde_json::json!({ "tool": tool });
        if let Some(info) = self.info(tool) {
            event["info"] = info;
        }
        event["codemode"] = ctx.codemode.into();
        for (key, value) in [
            ("sessionID", &ctx.session_id),
            ("agent", &ctx.agent),
            ("messageID", &ctx.message_id),
            ("id", &ctx.call_id),
        ] {
            event[key] = value.clone().into();
        }
        event["input"] = input.clone();
        match self
            .plugins
            .trigger(&self.key, "tool.execute.before", event)
            .await
        {
            Ok(out) => {
                if let Some(t) = out.get("tool").and_then(|t| t.as_str()) {
                    *tool = t.to_string();
                }
                *input = out.get("input").cloned().unwrap_or(serde_json::Value::Null);
                Ok(())
            }
            Err(oc_plugin::HookError::Tool {
                message,
                metadata,
                cause,
            }) => {
                let mut e = crate::plugins::with_cause(
                    oc_tools::ToolError::new(message),
                    cause.map(|c| *c),
                );
                if let Some(m) = metadata.and_then(|m| m.as_object().cloned()) {
                    e = e.with_metadata(m.into_iter().collect());
                }
                Err(e)
            }
            Err(oc_plugin::HookError::Declined(decline)) => {
                Err(crate::plugins::declined_tool_error(decline))
            }
            Err(oc_plugin::HookError::Failed(message)) => Err(oc_tools::ToolError::new(message)),
        }
    }

    async fn after(
        &self,
        tool: &str,
        input: &serde_json::Value,
        result: &mut Result<oc_tools::ToolResult, oc_tools::ToolError>,
        ctx: &ToolContext,
    ) {
        // The repair plugin is the first internal plugin: tell the model how to call a misplaced call's tool next
        // time. First, so the note survives when a long result is cut at the tool output limit.
        let misplaced = self.notes.lock().remove(&ctx.call_id);
        let in_program = self.in_program.lock().remove(&ctx.call_id);
        if let Some(note) = misplaced.and_then(|m| m.note(in_program)) {
            match result {
                Ok(r) => {
                    let mut content = vec![oc_schema::ToolContent::Text { text: note }];
                    content.extend(oc_tools::registry::normalize_content(
                        std::mem::take(&mut r.content),
                        r.output.as_ref(),
                    ));
                    r.content = content;
                }
                Err(e) if e.kind == ToolErrorKind::Failure => {
                    e.message = format!("{note}\n\n{}", e.message)
                }
                Err(_) => {}
            }
        }
        if let Some(plan) = &self.plan {
            plan.after(tool, input, result, ctx).await;
        }
        // The OpenCode Console plugin watches what a finished shell command started.
        if tool == "shell"
            && let Ok(r) = result
        {
            crate::console_watches::shell_completed(
                &self.key,
                &ctx.session_id,
                input,
                r.output.as_ref(),
            );
        }
        if !self.plugins.has_hook(&self.key, "tool.execute.after", None) {
            return;
        }
        let mut event = serde_json::json!({ "tool": tool });
        if let Some(info) = self.info(tool) {
            event["info"] = info;
        }
        event["codemode"] = ctx.codemode.into();
        for (key, value) in [
            ("sessionID", &ctx.session_id),
            ("agent", &ctx.agent),
            ("messageID", &ctx.message_id),
            ("id", &ctx.call_id),
        ] {
            event[key] = value.clone().into();
        }
        event["input"] = input.clone();
        match result {
            Ok(r) => {
                let mut v = serde_json::Map::new();
                if let Some(o) = &r.output {
                    v.insert("output".into(), o.clone());
                }
                v.insert(
                    "content".into(),
                    serde_json::to_value(&r.content).unwrap_or_default(),
                );
                if let Some(m) = &r.metadata {
                    v.insert(
                        "metadata".into(),
                        serde_json::Value::Object(m.clone().into_iter().collect()),
                    );
                }
                event["status"] = "completed".into();
                event["result"] = serde_json::Value::Object(v);
            }
            Err(e) if e.kind == ToolErrorKind::Failure => {
                let mut v = serde_json::json!({ "message": e.message });
                if let Some(m) = &e.metadata {
                    v["metadata"] = serde_json::Value::Object(m.clone().into_iter().collect());
                }
                event["status"] = "error".into();
                event["error"] = v;
            }
            // Declines, interrupts and defects are not `Tool.Error`s: no hook.
            Err(_) => return,
        }
        let out = match self
            .plugins
            .trigger(&self.key, "tool.execute.after", event.clone())
            .await
        {
            Ok(out) => out,
            Err(error) => {
                *result = Err(oc_tools::ToolError::new(error.to_string()));
                return;
            }
        };
        match result {
            Ok(r) => {
                if out.get("result") == event.get("result") {
                    return;
                }
                let next = out.get("result").cloned().unwrap_or_default();
                r.output = next.get("output").cloned();
                r.content = next
                    .get("content")
                    .cloned()
                    .and_then(|c| serde_json::from_value(c).ok())
                    .unwrap_or_default();
                r.metadata = next
                    .get("metadata")
                    .and_then(|m| m.as_object())
                    .map(|m| m.clone().into_iter().collect());
            }
            Err(e) => {
                if out.get("error") == event.get("error") {
                    return;
                }
                let next = out.get("error").cloned().unwrap_or_default();
                let mut error = oc_tools::ToolError::new(
                    next.get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or_default(),
                );
                if let Some(m) = next.get("metadata").and_then(|m| m.as_object()) {
                    error = error.with_metadata(m.clone().into_iter().collect());
                }
                *e = error;
            }
        }
    }
}

/// `tool.execute.after` for the plan agent (`plugin/plan.ts`).
struct PlanHooks {
    pub(super) dir: String,
}

#[async_trait]
impl oc_tools::registry::ExecuteHooks for PlanHooks {
    async fn after(
        &self,
        tool: &str,
        _input: &serde_json::Value,
        result: &mut Result<oc_tools::ToolResult, oc_tools::ToolError>,
        _ctx: &ToolContext,
    ) {
        if !matches!(tool, "edit" | "write" | "patch") {
            return;
        }
        if let Err(e) = result {
            let blocked = matches!(&e.cause, Some(oc_tools::tool::ErrorCause::PermissionRejected(m)) if m.starts_with("Permission denied:"));
            if blocked {
                *e = oc_tools::ToolError::new(format!(
                    "Cannot use {tool} to modify files outside the Plan directory: {}",
                    self.dir
                ));
            }
        }
    }
}

// ---------- execution driver (execution.ts) ----------

pub(super) struct ExecutionDriver {
    pub(super) engine: Arc<Engine>,
    pub(super) report: crate::subagent_report::SubagentReport,
}

#[async_trait]
impl Driver for ExecutionDriver {
    async fn started(&self, key: &str) {
        let jobs = &self.engine.app.jobs;
        // Bind before the started commit so a cancel arriving in that window still matches this generation.
        let before = jobs.current_generation(key);
        let r = self.engine.app.bus.commit_with(
            vec![
                SessionEvent::ExecutionStarted {
                    session_id: key.into(),
                }
                .into(),
            ],
            |c, _, _| Ok(crate::session::Sessions::claim(c, key)?),
        );
        match r {
            Ok(events) => {
                let seq = events
                    .first()
                    .and_then(|e| e.durable.as_ref())
                    .map(|d| d.seq)
                    .unwrap_or(0);
                let bound = if before.is_some_and(|b| b.1) {
                    before
                } else {
                    jobs.current_generation(key)
                };
                self.report.started(
                    key,
                    crate::subagent_report::Period {
                        started_seq: seq,
                        bound_generation: bound.filter(|b| b.1).map(|b| b.0),
                    },
                );
            }
            Err(e) => {
                tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle")
            }
        }
    }

    async fn drain(
        &self,
        key: &str,
        force: bool,
        scope: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        let r = self.engine.drain(key, force, scope, cancel).await;
        if let Err(DrainError::Failed(e)) = &r {
            tracing::error!(sessionID = key, error = %e, "Failed to drain Session");
        }
        r
    }

    /// One terminal observation per busy period: the terminal event, the claim release and the subagent report
    /// commit together; the report is delivered after the commit.
    async fn settled(&self, key: &str, exit: &Exit, reason: Option<Reason>) {
        use crate::subagent_report::Outcome;
        let app = &self.engine.app;
        let bus = &app.bus;
        let (event, outcome) = match exit {
            Exit::Success => (
                SessionEvent::ExecutionSucceeded {
                    session_id: key.into(),
                },
                Outcome::Succeeded,
            ),
            Exit::Interrupted => {
                let reason = match reason.unwrap_or(Reason::Shutdown) {
                    Reason::User => InterruptReason::User,
                    Reason::Shutdown => InterruptReason::Shutdown,
                    Reason::Inactivity => InterruptReason::Inactivity,
                };
                // Not an error, but the one trace of who stopped a run: the reason is not stored with the session.
                tracing::info!(sessionID = key, reason = ?reason, "Session execution interrupted");
                if reason == InterruptReason::Shutdown {
                    self.report.clear(key);
                    // Shutdown keeps the claim and the running job row for restart continuity.
                    let ev = vec![
                        SessionEvent::ExecutionInterrupted {
                            session_id: key.into(),
                            reason,
                        }
                        .into(),
                    ];
                    if let Err(e) = bus.commit(ev) {
                        tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle");
                    }
                    return;
                }
                (
                    SessionEvent::ExecutionInterrupted {
                        session_id: key.into(),
                        reason,
                    },
                    Outcome::Interrupted,
                )
            }
            Exit::Failure(e) => {
                let error = crate::errors::unknown(e);
                let message = error.message.clone();
                (
                    SessionEvent::ExecutionFailed {
                        session_id: key.into(),
                        error,
                    },
                    Outcome::Failed(message),
                )
            }
        };
        let interrupted = outcome == Outcome::Interrupted;
        // Claim the job generation before cancelling it so the settlement commit owns its outbox row.
        let settlement = self.report.prepare(app, key, outcome);
        if interrupted {
            // `jobs.cancel(sessionID)`: the job named after the session, i.e. a subagent run of this child.
            // This terminal lifecycle runs outside a location-scoped request upstream, so its job update is global.
            app.jobs.cancel_unlocated(key);
        }
        if let Err(e) = bus.commit_with(vec![event.into()], |c, _, _| settlement.commit(c)) {
            tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle");
            return;
        }
        // Best effort: a retained outbox row is recovered on the next restart.
        if let Err(e) = settlement.deliver(app).await {
            tracing::error!(sessionID = key, error = %e, "Subagent report delivery failed");
        }
    }
}
