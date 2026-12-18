//! `ToolHost` implementation: how tools call back into core.

mod catalog;
mod jobs;
mod mcp;
mod sessions;
mod skills;
mod subagent;
mod worktree;

use crate::app::App;
use crate::permission::{AssertInput, PermissionError as CoreError, Source};
use async_trait::async_trait;
use oc_schema::types::ModelRef;
use oc_tools::host::*;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub struct CoreHost {
    pub app: Arc<App>,
    /// Skills visible to this session's location.
    pub skills: Arc<Vec<SkillInfo>>,
    /// MCP skill manifests for this selected request, populated without reading file bodies.
    pub mcp_skill_entries:
        Arc<parking_lot::RwLock<std::collections::HashMap<String, oc_mcp::skills::McpSkill>>>,
    /// MCP manager of the session's location.
    pub mcp: Option<Arc<oc_mcp::manager::McpManager>>,
    /// Plugin location key of the session (`shell.create.before`).
    pub location: Option<String>,
    /// The engine, for generation calls tools make at the session's location (`Generate.image`).
    pub engine: Option<std::sync::Weak<crate::runner::Engine>>,
    /// The background Code Mode job the tools run inside (`Job.BlockingParent`): their own waits don't hold the
    /// session.
    pub blocking_parent: Option<String>,
    /// Location-level opt-in for `fetch("opencode:///api/...")`.
    pub opencode_api_enabled: bool,
    /// Project whose `env_secrets` are injected into shell tool environments,
    /// when the location enables the `env_secrets` flag.
    pub env_secret_project: Option<String>,
}

#[async_trait]
impl ToolHost for CoreHost {
    fn code_mode_api_enabled(&self) -> bool {
        self.opencode_api_enabled
    }

    /// `Npm.which(pkg)`: the package's current generation in the npm cache, then its `node_modules/.bin` entry.
    /// A package the cache has not installed resolves to `None`; this host does not install one on demand.
    async fn npm_which(&self, package: &str) -> Option<String> {
        let root = self
            .app
            .global
            .cache
            .join("npm")
            .join(oc_plugin::npm::cache_key(package));
        let generation = oc_plugin::npm::Npm::current(&root)?;
        oc_tools::util::npm_bin(&generation, package, None)
            .map(|p| p.to_string_lossy().into_owned())
    }

    async fn code_mode_api(
        &self,
        request: CodeModeApiRequest,
    ) -> Result<CodeModeApiResponse, String> {
        let api = self
            .app
            .code_mode_api()
            .ok_or_else(|| "opencode:// URLs are unavailable in this environment.".to_string())?;
        api(request).await
    }

    fn websearch(&self) -> Option<Arc<oc_tools::websearch::WebSearch>> {
        self.app.plugins.websearch_for(self.location.as_deref()?)
    }

    async fn check_permission(&self, r: PermissionRequest) -> Result<(), PermissionError> {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app
            .permissions
            .assert_not_denied(input)
            .await
            .map_err(|e| match e {
                CoreError::Declined => PermissionError::Declined,
                CoreError::Corrected { feedback } => PermissionError::Corrected { feedback },
                blocked @ CoreError::Blocked { .. } => PermissionError::Blocked {
                    message: blocked.to_string(),
                },
            })
    }

    async fn permission_rules(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Vec<oc_schema::types::PermissionRule> {
        self.app
            .permissions
            .configured_rules(session_id, Some(agent))
    }

    async fn permission_allows(&self, r: PermissionRequest) -> bool {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app.permissions.allows(input).await
    }

    async fn ask_permission(&self, r: PermissionRequest) -> Result<(), PermissionError> {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app
            .permissions
            .assert(input)
            .await
            .map_err(|e| match e {
                CoreError::Declined => PermissionError::Declined,
                CoreError::Corrected { feedback } => PermissionError::Corrected { feedback },
                blocked @ CoreError::Blocked { .. } => PermissionError::Blocked {
                    message: blocked.to_string(),
                },
            })
    }

    async fn ask_form(&self, request: FormRequest) -> Result<FormResponse, String> {
        let input = serde_json::json!({
            "sessionID": request.session_id,
            "title": request.title,
            "metadata": request.metadata,
            "fields": request.fields,
        });
        match self
            .app
            .forms
            .ask(&input)
            .await
            .map_err(|e| e.to_string())?
        {
            crate::form::State::Answered(a) => Ok(FormResponse::Answered(a)),
            crate::form::State::Cancelled(message) => Ok(FormResponse::Cancelled { message }),
            crate::form::State::Pending => Ok(FormResponse::Cancelled { message: None }),
        }
    }

    async fn load_instructions(&self, session_id: &str, paths: Vec<PathBuf>) -> Result<(), String> {
        self.load_instructions(session_id, paths).await
    }

    async fn get_skill(&self, id: &str) -> Result<Option<SkillInfo>, String> {
        self.get_skill(id).await
    }

    async fn load_skill_content(&self, id: &str) -> Result<Option<String>, String> {
        self.load_skill_content(id).await
    }

    async fn list_skills(&self) -> Result<Vec<SkillInfo>, String> {
        self.list_skills().await
    }

    async fn read_skill_file(&self, id: &str, file: &str) -> Result<Option<Vec<u8>>, String> {
        self.read_skill_file(id, file).await
    }

    async fn mcp_servers(&self) -> Result<Vec<String>, String> {
        self.mcp_servers().await
    }

    async fn mcp_resource_catalog(&self) -> Result<Value, String> {
        self.mcp_resource_catalog().await
    }

    async fn mcp_resources(&self, server: &str) -> Result<Value, String> {
        self.mcp_resources(server).await
    }

    async fn mcp_read_resource(&self, server: &str, uri: &str) -> Result<Option<Value>, String> {
        self.mcp_read_resource(server, uri).await
    }

    async fn mcp_call_tool(
        &self,
        server: &str,
        name: &str,
        args: Value,
        session_id: &str,
    ) -> Result<McpCallResult, McpCallError> {
        self.mcp_call_tool(server, name, args, session_id).await
    }

    async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
        self.session_get(session_id).await
    }

    async fn session_create(
        &self,
        parent_id: &str,
        title: &str,
        agent: &str,
        model: Option<ModelRef>,
    ) -> Result<SessionSummary, String> {
        self.session_create(parent_id, title, agent, model).await
    }

    async fn session_create_independent(
        &self,
        directory: &str,
        title: Option<&str>,
        agent: Option<&str>,
        model: Option<ModelRef>,
        prompt: Option<&str>,
    ) -> Result<SessionSummary, String> {
        self.session_create_independent(directory, title, agent, model, prompt)
            .await
    }

    async fn session_switch_agent(&self, session_id: &str, agent: &str) -> Result<(), String> {
        self.session_switch_agent(session_id, agent).await
    }

    async fn session_switch_model(&self, session_id: &str, model: ModelRef) -> Result<(), String> {
        self.session_switch_model(session_id, model).await
    }

    async fn session_prompt(
        &self,
        session_id: &str,
        text: &str,
        resume: Option<bool>,
    ) -> Result<(), String> {
        self.session_prompt(session_id, text, resume).await
    }

    async fn code_mode_agent(
        &self,
        request: CodeModeAgentRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.code_mode_agent(request, cancel).await
    }

    async fn code_mode_llm(
        &self,
        request: CodeModeAgentRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.code_mode_llm(request, cancel).await
    }

    async fn code_mode_worker_start(
        &self,
        request: CodeModeWorkerStartRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        self.code_mode_worker_start(request, cancel).await
    }

    async fn code_mode_worker_ask(
        &self,
        request: CodeModeWorkerAskRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.code_mode_worker_ask(request, cancel).await
    }

    async fn code_mode_worker_jobs(
        &self,
        child_session_id: &str,
    ) -> Result<Vec<CodeModeWorkerJob>, String> {
        self.code_mode_worker_jobs(child_session_id).await
    }

    async fn code_mode_worker_stop(&self, child_session_id: &str) -> Result<(), String> {
        self.code_mode_worker_stop(child_session_id).await
    }

    async fn code_mode_worker_close(&self, child_session_id: &str) -> Result<(), String> {
        self.code_mode_worker_close(child_session_id).await
    }

    async fn session_search(&self, input: Value, project_id: &str) -> Result<Value, String> {
        self.session_search(input, project_id).await
    }

    async fn session_read(&self, input: Value) -> Result<Value, String> {
        self.session_read(input).await
    }

    async fn session_children(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<String>, String> {
        self.session_children(session_id, limit).await
    }

    async fn session_cancel_jobs(&self, session_id: &str) -> Result<(), String> {
        self.session_cancel_jobs(session_id).await
    }

    async fn session_interrupt(&self, session_id: &str) -> Result<(), String> {
        self.session_interrupt(session_id).await
    }

    async fn session_rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.session_rename(session_id, title).await
    }

    async fn session_move(&self, session_id: &str, directory: &str) -> Result<(), String> {
        self.session_move(session_id, directory).await
    }

    async fn session_synthetic(&self, m: SyntheticMessage) -> Result<(), String> {
        self.session_synthetic(m).await
    }

    async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        self.job_start(start).await
    }

    async fn job_block(
        &self,
        id: &str,
        session_id: &str,
    ) -> Result<Option<JobBlockResult>, String> {
        self.job_block(id, session_id).await
    }

    async fn job_background(&self, id: &str) -> Result<Option<JobInfo>, String> {
        self.job_background(id).await
    }

    async fn job_wait(&self, id: &str) -> Result<Option<JobInfo>, String> {
        self.job_wait(id).await
    }

    async fn job_cancel(&self, id: &str) -> Result<(), String> {
        self.job_cancel(id).await
    }

    async fn job_complete_background(&self, notification_id: &str) -> Result<(), String> {
        self.job_complete_background(notification_id).await
    }

    async fn subagent_job_start(&self, recovery: JobRecovery) -> Result<(), String> {
        self.subagent_job_start(recovery).await
    }

    async fn subagent_running(&self, session_id: &str) -> bool {
        self.subagent_running(session_id).await
    }

    async fn session_environment(
        &self,
        session_id: &str,
    ) -> Option<std::collections::HashMap<String, String>> {
        self.session_environment(session_id).await
    }

    async fn shell_create_before(&self, invocation: &mut ShellInvocation) -> Result<(), String> {
        self.shell_create_before(invocation).await
    }

    async fn env_secret_summaries(
        &self,
        project_id: &str,
    ) -> Result<Vec<(String, String)>, String> {
        self.env_secret_summaries_impl(project_id).await
    }

    async fn scrub_env_secrets(
        &self,
        project_id: &str,
        result: &mut Result<oc_tools::tool::ToolResult, oc_tools::tool::ToolError>,
    ) -> Result<(), String> {
        self.scrub_env_secrets_impl(project_id, result).await
    }

    async fn worktree_create(&self, project_id: &str, name: &str) -> Result<Value, String> {
        self.worktree_create(project_id, name).await
    }

    async fn worktree_list(&self, project_id: &str) -> Result<Value, String> {
        self.worktree_list(project_id).await
    }

    async fn worktree_remove(
        &self,
        project_id: &str,
        directory: &str,
        force: bool,
    ) -> Result<(), WorktreeRemoveError> {
        self.worktree_remove(project_id, directory, force).await
    }

    async fn models_available(&self) -> Result<Vec<ModelSummary>, String> {
        self.models_available().await
    }

    async fn models_list(&self, types: &[String]) -> Result<Vec<ModelSummary>, String> {
        self.models_list(types).await
    }

    async fn generate_image(&self, request: Value) -> Result<Value, String> {
        self.generate_image(request).await
    }

    async fn generate_decisions(&self, request: Value) -> Result<Value, String> {
        self.generate_decisions(request).await
    }

    async fn generate_video_start(&self, request: Value) -> Result<Value, String> {
        self.generate_video_start(request).await
    }

    async fn generate_video_wait(&self, id: &str) -> Result<Value, String> {
        self.generate_video_wait(id).await
    }

    async fn generate_video_cancel(&self, id: &str) -> Result<(), String> {
        self.generate_video_cancel(id).await
    }

    async fn providers_list(&self) -> Result<Vec<ProviderSummary>, String> {
        self.providers_list().await
    }

    async fn agent_resolve(&self, name: &str) -> Result<Option<AgentSummary>, String> {
        self.agent_resolve(name).await
    }

    async fn session_cwd(&self, session_id: &str) -> Result<Option<SessionCwdInfo>, String> {
        self.session_cwd(session_id).await
    }

    async fn session_set_cwd(
        &self,
        session_id: &str,
        cwd: Option<&SessionCwdInfo>,
    ) -> Result<(), String> {
        self.session_set_cwd(session_id, cwd).await
    }

    async fn machine_cd_probe(
        &self,
        machine: &str,
        raw_path: &str,
        current_cwd: Option<&str>,
    ) -> MachineCdProbe {
        self.machine_cd_probe(machine, raw_path, current_cwd).await
    }
}
