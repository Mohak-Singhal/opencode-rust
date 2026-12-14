//! Launch options: CLI arguments, environment, and the initialize request.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{SDK_VERSION, env_truthy};
use crate::claude_agent::process::tools::{PendingTools, ToolServer};

// ---------------------------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------------------------

/// The `systemPrompt` option, as it reaches `initialize`.
#[derive(Debug, Clone, PartialEq)]
pub enum SystemPrompt {
    /// No option: `systemPrompt: [""]` (the login probe).
    Default,
    /// `{type: "preset", preset: "claude_code", snapshot: false, append}`.
    Preset { append: String },
    /// A replacement prompt: `systemPrompt: [text]`.
    Text(String),
}

/// Everything `query()` needs to start one `claude`.
pub struct Options {
    /// `pathToClaudeCodeExecutable`.
    pub executable: String,
    /// Runs script executables (`.js`, `.mjs`, `.ts`, `.tsx`, `.jsx`).
    pub bun: Option<PathBuf>,
    pub cwd: Option<String>,
    /// The `env` option (process env, connection env and isolation, before the SDK's additions).
    pub env: BTreeMap<String, String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub resume: Option<String>,
    pub session_id: Option<String>,
    pub include_partial_messages: bool,
    pub persist: bool,
    /// Claude Code native tools enabled for this query (the chat path leaves this empty).
    pub native_tools: Vec<String>,
    pub max_turns: Option<u8>,
    /// Disable Claude's thinking for inexpensive utility calls such as WebSearch.
    pub thinking_disabled: bool,
    pub system: SystemPrompt,
    /// PreToolUse/PostToolUse hooks (every chat and side call has them; the probe does not).
    pub hooks: Option<Arc<PendingTools>>,
    /// The `opencode` SDK MCP server, when tools are offered.
    pub tools: Option<Arc<ToolServer>>,
}

/// The flags `ProcessTransport.initialize()` passes (`Be` forms), in order.
pub fn args(options: &Options) -> Vec<String> {
    let mut args: Vec<String> = [
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
    ]
    .map(String::from)
    .to_vec();
    if options.thinking_disabled {
        args.push("--thinking=disabled".into());
    } else {
        args.push("--thinking=adaptive".into());
        args.push("--thinking-display=summarized".into());
    }
    if let Some(effort) = &options.effort {
        args.push(format!("--effort={effort}"));
    }
    if let Some(model) = &options.model {
        args.push(format!("--model={model}"));
    }
    if let Some(resume) = &options.resume {
        args.push(format!("--resume={resume}"));
    }
    if options.native_tools.is_empty() {
        args.push("--allowedTools=mcp__opencode__*".into());
    } else {
        args.push(format!("--allowedTools={}", options.native_tools.join(",")));
    }
    args.push(format!("--tools={}", options.native_tools.join(",")));
    if let Some(max_turns) = options.max_turns {
        args.push(format!("--max-turns={max_turns}"));
    }
    args.push("--setting-sources=".into());
    args.push("--strict-mcp-config".into());
    args.push("--permission-mode=dontAsk".into());
    if options.include_partial_messages {
        args.push("--include-partial-messages".into());
    }
    if let Some(id) = &options.session_id {
        args.push(format!("--session-id={id}"));
    }
    if !options.persist {
        args.push("--no-session-persistence".into());
    }
    args.push("--settings".into());
    args.push("{\"disableAllHooks\":true}".into());
    args
}

/// The SDK's additions to the `env` option (`Sx` and `ProcessTransport.initialize`).
pub fn final_env(mut env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    if env
        .get("CLAUDE_CODE_ENTRYPOINT")
        .is_none_or(String::is_empty)
    {
        env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-ts".into());
    }
    if env
        .get("CLAUDE_AGENT_SDK_VERSION")
        .is_none_or(String::is_empty)
    {
        env.insert("CLAUDE_AGENT_SDK_VERSION".into(), SDK_VERSION.into());
    }
    if !env
        .keys()
        .any(|k| k.to_uppercase() == "CLAUDE_CODE_SDK_READS_SESSION_STATE")
    {
        env.insert("CLAUDE_CODE_SDK_READS_SESSION_STATE".into(), "1".into());
    }
    env.remove("NODE_OPTIONS");
    if env_truthy(env.get("DEBUG_CLAUDE_AGENT_SDK").map(String::as_str)) {
        env.insert("DEBUG".into(), "1".into());
    } else {
        env.remove("DEBUG");
    }
    env
}

pub fn is_script(path: &str) -> bool {
    [".js", ".mjs", ".tsx", ".ts", ".jsx"]
        .iter()
        .any(|e| path.ends_with(e))
}

/// The `initialize` control request (`buildInitializeRequest`).
pub fn initialize_request(options: &Options) -> Value {
    let mut request = Map::new();
    request.insert("subtype".into(), json!("initialize"));
    if options.hooks.is_some() {
        request
            .insert("hooks".into(), json!({ "PreToolUse": [{ "hookCallbackIds": ["hook_0"] }], "PostToolUse": [{ "hookCallbackIds": ["hook_1"] }] }));
    }
    if let Some(server) = &options.tools {
        request.insert("sdkMcpServers".into(), json!(["opencode"]));
        if !env_truthy(
            std::env::var("CLAUDE_AGENT_SDK_DISABLE_MCP_MANIFESTS")
                .ok()
                .as_deref(),
        ) {
            request.insert(
                "sdkMcpServerManifests".into(),
                json!({ "opencode": server.manifest() }),
            );
        }
    }
    match &options.system {
        SystemPrompt::Default => {
            request.insert("systemPrompt".into(), json!([""]));
        }
        SystemPrompt::Text(text) => {
            request.insert("systemPrompt".into(), json!([text]));
        }
        SystemPrompt::Preset { append } => {
            request.insert("appendSystemPrompt".into(), json!(append));
            request.insert("systemPromptSnapshot".into(), json!(false));
        }
    }
    request.insert("skills".into(), json!([]));
    Value::Object(request)
}
