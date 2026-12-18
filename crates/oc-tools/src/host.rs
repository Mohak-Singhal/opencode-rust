//! Everything tools need from core (`ToolHost`). Core implements this trait once per
//! Location/session runtime. Every method has a default that reports the capability as
//! unavailable, so integration can be incremental.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use oc_schema::ModelRef;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

// Value types live in `types` (split for size) and are re-exported so
// `host::<Type>` paths are unchanged.
mod types;

pub use types::{
    AgentSummary, CodeModeAgentRequest, CodeModeApi, CodeModeApiHandler, CodeModeApiRequest,
    CodeModeApiResponse, CodeModeWorkerAskRequest, CodeModeWorkerJob, CodeModeWorkerStartRequest,
    FormField, FormOption, FormRequest, FormResponse, JobBlockResult, JobInfo, JobRecovery,
    JobStart, JobStatus, MachineCdProbe, McpCallError, McpCallResult, McpContent, ModelSummary,
    PermissionError, PermissionRequest, PermissionSource, ProviderSummary, SessionCwdInfo,
    SessionSummary, ShellInvocation, SkillInfo, SyntheticMessage, WorktreeRemoveError, unsupported,
};

/// Core services a tool may call.
#[async_trait]
pub trait ToolHost: Send + Sync {
    // ---------------------------------------------------------------- permissions & forms
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError>;

    /// `Permission.assertNotDenied`: fails only on a deny, never asks.
    async fn check_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
        Ok(())
    }

    /// The agent's and session's configured permission rules (`Permission.merge(agent.permissions,
    /// session.permissions)`), read only for a shell command the scanner can't analyze.
    async fn permission_rules(
        &self,
        _session_id: &str,
        _agent: &str,
    ) -> Vec<oc_schema::types::PermissionRule> {
        Vec::new()
    }

    /// `Permission.allows`: true only when the rules already allow the request; never asks.
    async fn permission_allows(&self, _request: PermissionRequest) -> bool {
        false
    }

    /// Whether `experimental.opencode_api` is enabled for this tool's location.
    fn code_mode_api_enabled(&self) -> bool {
        false
    }

    /// Dispatch a Code Mode API request through the local server router.
    async fn code_mode_api(
        &self,
        _request: CodeModeApiRequest,
    ) -> Result<CodeModeApiResponse, String> {
        Err(unsupported("the in-process OpenCode API"))
    }

    async fn ask_form(&self, _request: FormRequest) -> Result<FormResponse, String> {
        Err(unsupported("forms"))
    }

    /// Stored env-secret summaries `(name, scope)` visible to a project
    /// (`EnvSecret.list` for the `request_secret` tool; values never cross).
    async fn env_secret_summaries(
        &self,
        _project_id: &str,
    ) -> Result<Vec<(String, String)>, String> {
        Err(unsupported("env secrets"))
    }

    /// Scrubs env-secret values (and their encoded variants) from a finished
    /// tool result (`tool.execute.after` env-secret plugin). No-op default.
    async fn scrub_env_secrets(
        &self,
        _project_id: &str,
        _result: &mut Result<crate::tool::ToolResult, crate::tool::ToolError>,
    ) -> Result<(), String> {
        Ok(())
    }

    /// The web search service of the session's location (`None`: the tool's own service).
    fn websearch(&self) -> Option<std::sync::Arc<crate::websearch::WebSearch>> {
        None
    }

    // ---------------------------------------------------------------- instructions (read tool)
    /// `SessionInstructions.load({sessionID, paths})` for nested AGENTS.md files.
    async fn load_instructions(
        &self,
        _session_id: &str,
        _paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        Ok(())
    }

    // ---------------------------------------------------------------- skills
    async fn get_skill(&self, _id: &str) -> Result<Option<SkillInfo>, String> {
        Err(unsupported("skills"))
    }

    /// Loads the instructions for a selected skill after its `skill` permission has been checked.
    async fn load_skill_content(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.get_skill(id).await?.map(|skill| skill.content))
    }

    /// Reads one in-memory skill file. Implementations may fetch a manifest-listed remote file lazily.
    async fn read_skill_file(&self, id: &str, file: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(skill) = self.get_skill(id).await? else {
            return Ok(None);
        };
        let value = if file == "SKILL.md" {
            Some(skill.content)
        } else {
            skill
                .files
                .into_iter()
                .find(|(path, _)| path == file)
                .map(|(_, content)| content)
        };
        Ok(value.map(String::into_bytes))
    }

    async fn list_skills(&self) -> Result<Vec<SkillInfo>, String> {
        Ok(Vec::new())
    }

    // ---------------------------------------------------------------- sessions / agents / models
    async fn session_get(&self, _session_id: &str) -> Result<SessionSummary, String> {
        Err(unsupported("sessions"))
    }

    async fn session_create(
        &self,
        _parent_id: &str,
        _title: &str,
        _agent: &str,
        _model: Option<ModelRef>,
    ) -> Result<SessionSummary, String> {
        Err(unsupported("sessions"))
    }

    async fn session_create_independent(
        &self,
        _directory: &str,
        _title: Option<&str>,
        _agent: Option<&str>,
        _model: Option<ModelRef>,
        _prompt: Option<&str>,
    ) -> Result<SessionSummary, String> {
        Err(unsupported("sessions"))
    }

    async fn session_switch_agent(&self, _session_id: &str, _agent: &str) -> Result<(), String> {
        Err(unsupported("sessions"))
    }

    async fn session_switch_model(
        &self,
        _session_id: &str,
        _model: ModelRef,
    ) -> Result<(), String> {
        Err(unsupported("sessions"))
    }

    /// `sessions.prompt({sessionID, text, resume?})`.
    async fn session_prompt(
        &self,
        _session_id: &str,
        _text: &str,
        _resume: Option<bool>,
    ) -> Result<(), String> {
        Err(unsupported("sessions"))
    }

    /// Session children, in updated-descending order, limited to 1000 by the interrupt plugin.
    /// The 2.4.2 session search/list tool reads the database at the selected project.
    async fn session_search(&self, _input: Value, _project_id: &str) -> Result<Value, String> {
        Err(unsupported("session search"))
    }

    /// The 2.4.2 session read tool reads through compaction boundaries.
    async fn session_read(&self, _input: Value) -> Result<Value, String> {
        Err(unsupported("session read"))
    }

    async fn session_children(
        &self,
        _session_id: &str,
        _limit: usize,
    ) -> Result<Vec<String>, String> {
        Err(unsupported("session children"))
    }

    /// Cancel all active jobs owned by this session, before and after its interruption.
    async fn session_cancel_jobs(&self, _session_id: &str) -> Result<(), String> {
        Err(unsupported("session job cancellation"))
    }

    async fn session_interrupt(&self, _session_id: &str) -> Result<(), String> {
        Err(unsupported("session interruption"))
    }

    async fn session_rename(&self, _session_id: &str, _title: &str) -> Result<(), String> {
        Err(unsupported("sessions"))
    }

    /// `session.move({sessionID, directory, delivery:"steer"})`.
    async fn session_move(&self, _session_id: &str, _directory: &str) -> Result<(), String> {
        Err(unsupported("sessions"))
    }

    async fn session_synthetic(&self, _message: SyntheticMessage) -> Result<(), String> {
        Ok(())
    }

    /// Session environment variables (`SessionEnvironment.get`); `None` → process env.
    async fn session_environment(&self, _session_id: &str) -> Option<HashMap<String, String>> {
        None
    }

    async fn agent_resolve(&self, _name: &str) -> Result<Option<AgentSummary>, String> {
        Err(unsupported("agents"))
    }

    async fn models_available(&self) -> Result<Vec<ModelSummary>, String> {
        Err(unsupported("models"))
    }

    /// Enabled models of the given types (`ctx.model.list({types})`), chat when none are given.
    async fn models_list(&self, _types: &[String]) -> Result<Vec<ModelSummary>, String> {
        Err(unsupported("models"))
    }

    /// Starts a child session for Code Mode's opt-in `agent()` global.
    async fn code_mode_agent(
        &self,
        _request: CodeModeAgentRequest,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        Err(unsupported("Code Mode agent()"))
    }

    /// Makes a single, history-free model call for Code Mode's opt-in `llm()` global.
    async fn code_mode_llm(
        &self,
        _request: CodeModeAgentRequest,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        Err(unsupported("Code Mode llm()"))
    }

    async fn code_mode_worker_start(
        &self,
        _request: CodeModeWorkerStartRequest,
        _cancel: CancellationToken,
    ) -> Result<String, String> {
        Err(unsupported("Code Mode agent.start()"))
    }

    async fn code_mode_worker_ask(
        &self,
        _request: CodeModeWorkerAskRequest,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        Err(unsupported("Code Mode worker ask()"))
    }

    async fn code_mode_worker_jobs(
        &self,
        _child_session_id: &str,
    ) -> Result<Vec<CodeModeWorkerJob>, String> {
        Err(unsupported("Code Mode worker jobs()"))
    }

    async fn code_mode_worker_stop(&self, _child_session_id: &str) -> Result<(), String> {
        Err(unsupported("Code Mode worker stop()"))
    }

    async fn code_mode_worker_close(&self, _child_session_id: &str) -> Result<(), String> {
        Err(unsupported("Code Mode worker close()"))
    }

    async fn providers_list(&self) -> Result<Vec<ProviderSummary>, String> {
        Err(unsupported("providers"))
    }

    /// `Generate.image` at the session's location: a `Generate.ImageRequest` JSON body in, the
    /// `Generate.ImageResult` JSON out; a failure is the generate error's message.
    async fn generate_image(&self, _request: Value) -> Result<Value, String> {
        Err(unsupported("image generation"))
    }

    /// `Generate.decisions` at the session's location: a `Generate.DecisionRequest` JSON body in, the
    /// `Generate.DecisionResult` JSON out.
    async fn generate_decisions(&self, _request: Value) -> Result<Value, String> {
        Err(unsupported("decision generation"))
    }

    /// `VideoGeneration.start` at the session's location: returns `{ "id": "video_...", "status": "running" }`.
    async fn generate_video_start(&self, _request: Value) -> Result<Value, String> {
        Err(unsupported("video generation"))
    }

    /// `VideoGeneration.wait` at the session's location: returns completed `{ status: "completed", blobs: [...] }`
    /// or `{ status: "error", reason, error }`.
    async fn generate_video_wait(&self, _id: &str) -> Result<Value, String> {
        Err(unsupported("video generation"))
    }

    /// `VideoGeneration.cancel` at the session's location (best effort).
    async fn generate_video_cancel(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }

    // ---------------------------------------------------------------- jobs
    async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        // Default: run inline in the background with no job registry.
        let info = JobInfo {
            id: start.id.clone(),
            kind: start.kind.clone(),
            title: start.title.clone(),
            status: JobStatus::Running,
            started_at: crate::util::now_ms(),
            completed_at: None,
            output: None,
            error: None,
            notification_id: None,
        };
        tokio::spawn(start.run);
        Ok(info)
    }

    /// Wait for the job; `Backgrounded` when the user moves it to the background.
    async fn job_block(
        &self,
        _id: &str,
        _session_id: &str,
    ) -> Result<Option<JobBlockResult>, String> {
        Err(unsupported("jobs"))
    }

    async fn job_background(&self, _id: &str) -> Result<Option<JobInfo>, String> {
        Ok(None)
    }

    async fn job_wait(&self, _id: &str) -> Result<Option<JobInfo>, String> {
        Ok(None)
    }

    async fn job_cancel(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn job_complete_background(&self, _notification_id: &str) -> Result<(), String> {
        Ok(())
    }

    /// `SubagentJob.start(recovery)`.
    async fn subagent_job_start(&self, _recovery: JobRecovery) -> Result<(), String> {
        Ok(())
    }

    /// Whether the child session is draining in this process or its subagent job is still running
    /// (`sessions.active.has(id) || jobs.get(id)?.status === "running"`).
    async fn subagent_running(&self, _session_id: &str) -> bool {
        false
    }

    // ---------------------------------------------------------------- shell
    /// `shell.create.before` plugin hook.
    async fn shell_create_before(&self, _invocation: &mut ShellInvocation) -> Result<(), String> {
        Ok(())
    }

    // ---------------------------------------------------------------- worktrees
    async fn worktree_create(&self, _project_id: &str, _name: &str) -> Result<Value, String> {
        Err(unsupported("worktrees"))
    }

    async fn worktree_list(&self, _project_id: &str) -> Result<Value, String> {
        Err(unsupported("worktrees"))
    }

    async fn worktree_remove(
        &self,
        _project_id: &str,
        _directory: &str,
        _force: bool,
    ) -> Result<(), WorktreeRemoveError> {
        Err(WorktreeRemoveError::Other(unsupported("worktrees")))
    }

    // ---------------------------------------------------------------- MCP
    async fn mcp_servers(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    /// `{resources, templates}` across all servers.
    async fn mcp_resource_catalog(&self) -> Result<Value, String> {
        Err(unsupported("MCP"))
    }

    /// `{resources, templates}` for one server.
    async fn mcp_resources(&self, _server: &str) -> Result<Value, String> {
        Err(unsupported("MCP"))
    }

    /// `Mcp.ResourceContent` (`{server, uri, contents}`) or `None` when not connected.
    async fn mcp_read_resource(&self, _server: &str, _uri: &str) -> Result<Option<Value>, String> {
        Err(unsupported("MCP"))
    }

    async fn mcp_call_tool(
        &self,
        _server: &str,
        _name: &str,
        _args: Value,
        _session_id: &str,
    ) -> Result<McpCallResult, McpCallError> {
        Err(McpCallError::Other(unsupported("MCP")))
    }

    // ---------------------------------------------------------------- formatter support
    /// `Npm.which(pkg)` (may install the package).
    async fn npm_which(&self, _package: &str) -> Option<String> {
        None
    }

    // ---------------------------------------------------------------- file change notifications
    /// Called after mutation tools changed files (watchers/LSP when they exist upstream).
    async fn files_changed(&self, _session_id: &str, _paths: &[PathBuf]) {}

    // ---------------------------------------------------------------- machines / cd
    async fn session_cwd(&self, _session_id: &str) -> Result<Option<SessionCwdInfo>, String> {
        Ok(None)
    }

    async fn session_set_cwd(
        &self,
        _session_id: &str,
        _cwd: Option<&SessionCwdInfo>,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn machine_cd_probe(
        &self,
        machine: &str,
        _raw_path: &str,
        _current_cwd: Option<&str>,
    ) -> MachineCdProbe {
        MachineCdProbe::UnknownMachine(machine.to_string())
    }
}
