//! Automation check environments and the runner execution/tool adapters.

mod driver;
mod hooks;
mod local_tools;

use super::Engine;
use crate::agent::Agent;
use crate::location::Location;
use oc_schema::types::SessionInfo;
use oc_tools::tool::{ToolConfig, ToolContext};
use oc_tools::{Registry, Snapshot};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) use self::driver::{ExecutionDriver, GitSnapshots};
use self::hooks::{CoreHooks, PlanHooks};
pub(super) use self::local_tools::{LocalTools, RunnerTools};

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
    // reason: each parameter is an independent input; a parameter struct would only rename them.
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
            env_secret_project: oc_config::flag::enabled(&env.location.entries, "env_secrets")
                .then(|| env.location.project.id.clone()),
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

// ---------- execution driver (execution.ts) ----------
