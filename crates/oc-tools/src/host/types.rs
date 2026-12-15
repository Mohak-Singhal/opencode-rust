//! Wire/host value types shared between `oc-tools` and its `ToolHost` implementation.
//! Split from `host` for size; re-exported by `host` so paths are unchanged.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use oc_schema::{Metadata, ModelRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `source: {type:"tool", messageID, id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSource {
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "id")]
    pub call_id: String,
}

/// `Permission.assert` input.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionRequest {
    pub session_id: String,
    pub agent: Option<String>,
    pub action: String,
    pub resources: Vec<String>,
    /// What an "always" reply persists. `None` when the leaf passes no `save` (question).
    pub save: Option<Vec<String>>,
    pub metadata: Option<Metadata>,
    pub source: PermissionSource,
}

/// An HTTP API request issued in-process by Code Mode's `opencode://` URL scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeModeApiRequest {
    pub method: String,
    pub url: String,
    pub directory: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A response body from an in-process Code Mode API request. Dropping the stream cancels the response body.
pub type CodeModeApiBody = futures::stream::BoxStream<'static, Result<Vec<u8>, String>>;

/// Streaming response to an in-process Code Mode API request.
pub struct CodeModeApiResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: CodeModeApiBody,
}

/// The in-process HTTP API service installed by the server.
pub type CodeModeApiHandler = dyn Fn(CodeModeApiRequest) -> BoxFuture<'static, Result<CodeModeApiResponse, String>>
    + Send
    + Sync;
pub type CodeModeApi = Arc<CodeModeApiHandler>;

/// `Permission.assert` failures.
#[derive(Debug, Clone, PartialEq)]
pub enum PermissionError {
    /// User declined (defect tunnel; ends the step).
    Declined,
    /// Declined with feedback (`Permission.CorrectedError`): model-visible feedback.
    Corrected { feedback: String },
    /// A deny rule matched (`Permission.BlockedError`): its message.
    Blocked { message: String },
    /// Location shut down while waiting.
    LocationClosed,
    /// Session not found or other error.
    Other { message: String },
}

impl PermissionError {
    /// Convert into the cause/defect form leaves use.
    pub fn into_tool_error(self, leaf_message: impl Into<String>) -> crate::tool::ToolError {
        use crate::tool::{ErrorCause, ToolError};
        match self {
            PermissionError::Declined => ToolError::declined(),
            PermissionError::LocationClosed => ToolError::location_closed(),
            PermissionError::Corrected { feedback } => {
                ToolError::with_cause(leaf_message, ErrorCause::PermissionRejected(feedback))
            }
            PermissionError::Blocked { message } => {
                ToolError::with_cause(leaf_message, ErrorCause::PermissionRejected(message))
            }
            PermissionError::Other { message } => {
                ToolError::with_cause(leaf_message, ErrorCause::Error(message))
            }
        }
    }
}

/// `Form.Field` option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormOption {
    pub value: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `Form.Field`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `string` | `multiselect`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    pub options: Vec<FormOption>,
    pub custom: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormRequest {
    pub session_id: String,
    pub title: String,
    pub metadata: Metadata,
    pub fields: Vec<FormField>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FormResponse {
    /// Answers keyed by field key (string, array of strings, ...).
    Answered(Metadata),
    Cancelled {
        message: Option<String>,
    },
}

/// `Skill.Info` subset.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillInfo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Absolute path of the skill file, or a `skill://<id>/SKILL.md` URI for a skill that lives in memory.
    pub path: PathBuf,
    pub content: String,
    /// The in-memory files of a `skill://` skill besides `SKILL.md` (`Skill.files`), by path from its root.
    pub files: Vec<(String, String)>,
}

/// Session summary for subagent/opencode tools.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub parent_id: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    /// The session's location directory (`session.location.directory`).
    pub directory: String,
}

/// One Code Mode `agent()` or `llm()` request. The output schema is advisory to the model and
/// enforced again on the returned JSON value by the Code Mode extension.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeModeAgentRequest {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub prompt: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub system: Option<String>,
    pub label: Option<String>,
    pub schema: Option<Value>,
    pub max_depth: Option<usize>,
}

/// Starts a persistent Code Mode worker child session.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeModeWorkerStartRequest {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub label: Option<String>,
    pub max_depth: Option<usize>,
}

/// One turn sent to a persistent Code Mode worker.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeModeWorkerAskRequest {
    pub session_id: String,
    pub child_session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub prompt: String,
    pub schema: Option<Value>,
    pub max_depth: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodeModeWorkerJob {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub command: Option<String>,
    pub started_at: i64,
}

/// `Agent.Info` subset.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    /// `primary` | `subagent` | `all`.
    pub mode: String,
    pub hidden: bool,
    pub description: Option<String>,
    pub model: Option<ModelRef>,
}

/// A model entry from `models.available()` / `model.list()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelSummary {
    pub provider_id: String,
    pub id: String,
    pub name: String,
    pub family: Option<String>,
    /// Release timestamp ms (0 when unknown).
    pub released: f64,
    pub variants: Vec<String>,
    /// `Model.Info.cost` encoded JSON.
    pub cost: Value,
    /// `alpha` | `beta` | `deprecated` | `active`.
    pub status: String,
    /// `capabilities.input` (`text`, `image`, ...).
    pub input: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderSummary {
    pub id: String,
    pub name: String,
}

/// Job recovery descriptor (`Job.Recovery`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum JobRecovery {
    /// A Code Mode script moved to the background (`full_codemode`, 2.3.1 #64343).
    #[serde(rename = "codemode")]
    Codemode {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "jobID")]
        job_id: String,
    },
    #[serde(rename = "shell")]
    Shell {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "shellID")]
        shell_id: String,
        command: String,
    },
    #[serde(rename = "subagent")]
    Subagent {
        #[serde(rename = "parentSessionID")]
        parent_session_id: String,
        #[serde(rename = "childSessionID")]
        child_session_id: String,
        agent: String,
        description: String,
        /// The child's background work still running when it reported (`outstanding`, 2.3.1 #64026): a report's
        /// state and its still-running list come from this snapshot. Absent before the report and on older rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outstanding: Option<Vec<serde_json::Value>>,
    },
    /// A background `experimental_image_generate` job.
    #[serde(rename = "image")]
    Image {
        #[serde(rename = "sessionID")]
        session_id: String,
        path: String,
        model: String,
    },
    /// A background `generate_video` job.
    #[serde(rename = "video")]
    Video {
        #[serde(rename = "sessionID")]
        session_id: String,
        path: String,
        #[serde(rename = "videoID")]
        video_id: String,
    },
}

/// `Job.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Running,
    Completed,
    Error,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Completed => "completed",
            JobStatus::Error => "error",
            JobStatus::Cancelled => "cancelled",
        }
    }
}

/// `Job.Info`.
#[derive(Debug, Clone, PartialEq)]
pub struct JobInfo {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub status: JobStatus,
    pub started_at: u64,
    pub completed_at: Option<u64>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub notification_id: Option<String>,
}

/// `Job.start` input. `run` resolves to the job output text or an error message.
pub struct JobStart {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub metadata: Metadata,
    pub recovery: Option<JobRecovery>,
    pub run: BoxFuture<'static, Result<String, String>>,
}

/// `Job.block` result.
#[derive(Debug, Clone, PartialEq)]
pub enum JobBlockResult {
    Finished(JobInfo),
    Backgrounded(JobInfo),
}

/// `sessions.synthetic(...)` input (background completion notifications).
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticMessage {
    pub id: Option<String>,
    pub session_id: String,
    pub description: String,
    pub text: String,
    pub metadata: Metadata,
    /// Admitted outside any location: upstream 2.3.0 tells a session how a shell command ended from the shell
    /// service's own scope, which outlives the location (`shell.watch`), so the notice's events carry none.
    pub unlocated: bool,
}

/// Shell invocation passed through the `shell.create.before` plugin hook.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellInvocation {
    pub command: String,
    pub cwd: String,
    pub timeout: u64,
    pub shell: String,
    pub env: HashMap<String, String>,
}

/// Worktree removal failure classes (`opencode.ts removeFailure`).
#[derive(Debug, Clone, PartialEq)]
pub enum WorktreeRemoveError {
    DirectoryUnavailable,
    InvalidDirectory,
    StrategyUnavailable { strategy: String },
    ForceRequired,
    Other(String),
}

/// MCP tool call content part.
#[derive(Debug, Clone, PartialEq)]
pub enum McpContent {
    Text(String),
    /// image/audio/blob data (base64) with its mime; `uri` names an embedded resource's blob.
    Data {
        data: String,
        mime: String,
        uri: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpCallResult {
    pub content: Vec<McpContent>,
    pub structured: Option<Value>,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum McpCallError {
    /// `MCP.NotFoundError` (server).
    NotFound {
        server: String,
    },
    /// `MCP.ToolCallError` (message).
    ToolCall {
        message: String,
    },
    Other(String),
}

pub fn unsupported(what: &str) -> String {
    format!("{what} is not available")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCwdInfo {
    pub kind: String,
    pub environment_id: String,
    pub absolute: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineCdProbe {
    Directory { absolute: String, home: String },
    NotFound(String),
    NotDirectory(String),
    Offline(String),
    UnknownMachine(String),
    Failed(String),
}
