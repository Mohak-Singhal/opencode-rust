//! The session runner (`core/session/runner/llm.ts`, `context.ts`, `model-request.ts`) and the
//! execution driver (`core/session/execution.ts`).

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use oc_ai::Client;
use oc_ai::types::ToolDefinition;
use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::message::{CompactionStatus, ToolState};
use oc_schema::types::{ModelRef, SessionError, SessionInfo};
use oc_tools::{Registry, Snapshot};

use crate::agent::{Agent, Agents};
use crate::app::App;
use crate::bus::Bus;
use crate::coordinator::Driver;
use crate::instructions::Source;
use crate::location::Location;
use crate::models::Models;

mod console;
mod context;
mod drain;
mod locations;
mod registry;
mod turn;

pub const CONTINUE_AFTER_OUTPUT_LIMIT: &str = "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, or repeat yourself. Break the remaining work into smaller pieces.";
pub const CONTINUE_AFTER_EMPTY_RESPONSE: &str = "Your last response ended without any visible output or tool call. Continue the task and respond with your answer or next tool call.";

pub struct Engine {
    pub app: Arc<App>,
    pub models: Models,
    pub client: Client,
    pub registry: Registry,
    pub shell: Arc<oc_tools::shell::service::ShellService>,
    locations: Mutex<HashMap<String, Arc<Location>>>,
    snapshots: Mutex<HashMap<String, Arc<oc_git::Snapshots>>>,
    mcps: tokio::sync::Mutex<HashMap<String, Arc<oc_mcp::manager::McpManager>>>,
    titles: Mutex<std::collections::HashSet<String>>,
    /// Config watch task per location directory.
    watches: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// OpenCode Console config task per location directory (polling and `credential.switched`).
    consoles: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// `opencode.home-memory` maintenance task per active home-folder Location.
    home_memories: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// The OpenCode Console skill download in flight per location.
    console_skill_downloads: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// The built-in `opencode.goal` plugin (`/goal`).
    pub goals: crate::goal::Goals,
    /// Background summaries held per session (`compaction.background`).
    pub(crate) precomputed: Mutex<HashMap<String, crate::compaction::Precomputed>>,
    /// Automations (the top-level `automations` setting).
    pub automations: Arc<crate::automation::Automations>,
    /// Tools tests register in every location after the built-ins (a stand-in for a plugin's tool transform).
    #[doc(hidden)]
    pub extra_tools: Mutex<Vec<Arc<dyn oc_tools::Tool>>>,
    /// Routes that rejected a thinking block sent back with an empty signature, shared by every Session on them.
    pub signatures: Arc<crate::thinking_signature::ThinkingSignature>,
    /// Persistent Code Mode REPL sessions (`codemode_repl` flag; leaf-1.2.2).
    pub repl: Arc<crate::codemode::codemode_repl::ReplService>,
    me: std::sync::Weak<Engine>,
}

#[derive(Clone)]
pub struct Selected {
    pub session: SessionInfo,
    pub location: Arc<Location>,
    pub agents: Agents,
    pub agent: Agent,
    pub permissions: Vec<oc_schema::types::PermissionRule>,
    pub snapshot: Snapshot,
    pub sources: Arc<Vec<Source>>,
    pub skills: Vec<oc_config::sources::Skill>,
    /// Listed MCP skill manifests for lazy body/resource reads during this selected request.
    pub mcp_skill_entries: Arc<parking_lot::RwLock<HashMap<String, oc_mcp::skills::McpSkill>>>,
    pub mcp: Arc<oc_mcp::manager::McpManager>,
}

#[derive(Clone)]
pub struct Loaded {
    pub sel: Selected,
    pub resolved: oc_ai::catalog::ResolvedModel,
    pub messages: Vec<Message>,
    pub initial: String,
    /// `initial` per instruction source (key, text).
    pub rendered: Vec<(String, String)>,
    /// The web search tool's context/compaction/generate hook: no tool while web search is disabled or policy
    /// removed every provider (2.2.7).
    pub websearch_disabled: bool,
}

/// `modelTools({model, websearch})` (`tool/model-policy.ts`, 2.4.1 #64515): the built-in tools hidden for a request
/// with `model`: `edit` and `write` for GPT-5+, which edits with `patch`, `patch` for every other model, and
/// `websearch` while web search is unavailable. (`full_codemode` also hides `glob`, `grep` and `webfetch`, which opencode-rs
/// leaves unregistered under that flag.)
pub fn model_hidden_tools(
    model: &oc_ai::catalog::types::ModelInfo,
    websearch_disabled: bool,
) -> Vec<&'static str> {
    let mut hidden = Vec::new();
    if websearch_disabled {
        hidden.push("websearch");
    }
    if oc_tools::tools::patch::uses_patch(&model.id, &model.model_id) {
        hidden.extend(["edit", "write"]);
    } else {
        hidden.push("patch");
    }
    hidden
}

/// `SessionRunnerModel.resolve` for a session without a model: the selected agent's configured model (and
/// variant) when it is available, before the default.
pub(crate) fn agent_model(catalog: &oc_ai::catalog::Catalog, agent: &Agent) -> Option<ModelRef> {
    let m = agent.model.as_ref()?;
    catalog
        .available_models()
        .iter()
        .any(|info| info.provider_id == m.provider_id && info.id == m.id)
        .then(|| m.clone())
}

/// `Flag.enabled("full_codemode")` at a location: off in a release build unless named or turned on by `all` or
/// `all_flags` (no longer opt-in only since 2.4.1). REPL armed at a location: `full_codemode && codemode_repl`
/// (upstream context.ts:196).
pub fn flag_enabled_full_and_repl(entries: &[oc_config::schema::Entry]) -> bool {
    oc_config::flag::enabled(entries, "full_codemode")
        && oc_config::flag::enabled(entries, "codemode_repl")
}

pub fn full_codemode(entries: &[oc_config::schema::Entry]) -> bool {
    oc_config::flag::enabled(entries, "full_codemode")
}

fn agent_not_found(id: &str) -> anyhow::Error {
    crate::errors::StepFailed(SessionError::new(
        "unknown",
        format!("Agent not found: \"{id}\""),
    ))
    .into()
}

impl Engine {
    pub fn new(app: Arc<App>, services: &oc_tools::tools::Services) -> Arc<Engine> {
        let mut registry = Registry::default();
        oc_tools::tools::register_builtins(&mut registry, services);
        let models = Models::new(
            app.db.clone(),
            app.bus.clone(),
            oc_util::version::CHANNEL,
            &app.version,
        );
        models.set_plugins(app.plugins.clone());
        models.set_lock_root(app.global.locks());
        app.plugins.add_websearch(services.websearch.clone());
        let automations = crate::automation::Automations::new(&app);
        let repl_db = app.db.clone();
        let repl_service =
            app.sessions.repl.clone().unwrap_or_else(|| {
                crate::codemode::codemode_repl::ReplService::new(repl_db.clone())
            });
        Arc::new_cyclic(|me| Engine {
            app,
            models,
            client: Client::new(),
            registry,
            shell: services.shell.clone(),
            locations: Mutex::new(HashMap::new()),
            snapshots: Mutex::new(HashMap::new()),
            mcps: tokio::sync::Mutex::new(HashMap::new()),
            titles: Mutex::new(Default::default()),
            watches: Mutex::new(HashMap::new()),
            consoles: Mutex::new(HashMap::new()),
            home_memories: Mutex::new(HashMap::new()),
            console_skill_downloads: Mutex::new(HashMap::new()),
            goals: Default::default(),
            precomputed: Mutex::new(HashMap::new()),
            automations: {
                automations.set_engine(me.clone());
                automations
            },
            extra_tools: Mutex::new(Vec::new()),
            signatures: Arc::new(crate::thinking_signature::ThinkingSignature::new()),
            repl: repl_service,
            me: me.clone(),
        })
    }

    /// Install this engine as the app's execution driver.
    pub fn install(self: &Arc<Self>) {
        let driver: Arc<dyn Driver> = Arc::new(ExecutionDriver {
            engine: self.clone(),
            report: Default::default(),
        });
        if self
            .app
            .coordinator
            .set(crate::coordinator::Coordinator::new(driver))
            .is_ok()
        {
            self.goal_spawn();
            // The warming plugin pings through this engine and learns of request ends and deletions from the bus.
            self.app
                .plugins
                .warming
                .set_generator(Arc::new(crate::warming::EngineGenerator(Arc::downgrade(
                    self,
                ))));
            self.app.plugins.warming.listen(self.app.bus.subscribe());
            self.app
                .plugins
                .set_tool_source(Arc::new(RunnerTools(Arc::downgrade(self))));
            // Plugin MCP transforms changed: reconcile the location's servers.
            let mut changes = self.app.plugins.subscribe_changes();
            let me = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    let change = match changes.recv().await {
                        Ok(c) => c,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    };
                    if change.domain != "mcp" {
                        continue;
                    }
                    let Some(engine) = me.upgrade() else { break };
                    let Some(location) = engine.locations.lock().get(&change.key).cloned() else {
                        continue;
                    };
                    let key = location.directory.display().to_string();
                    let mcp = engine.mcps.lock().await.get(&key).cloned();
                    if let Some(mcp) = mcp {
                        mcp.set_servers(crate::mcp::servers(&engine.app.plugins, &location).await)
                            .await;
                    }
                }
            });
            // Hourly retention sweeps (`tool-output.ts`, `shell.ts`, `video-generation.ts`).
            let data = self.app.global.data.clone();
            let shell = Arc::downgrade(&self.shell);
            let engine_cleanup = Arc::downgrade(self);
            tokio::spawn(async move {
                if let Some(engine) = engine_cleanup.upgrade() {
                    let _ = engine.recover_video_jobs();
                }
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
                loop {
                    tick.tick().await;
                    let d = data.clone();
                    let _ = tokio::task::spawn_blocking(move || oc_tools::tool_output::cleanup(&d))
                        .await;
                    if let Some(engine) = engine_cleanup.upgrade() {
                        let _ = engine.cleanup_video_jobs();
                    }
                    // Keeps the files of commands the process daemon still runs.
                    let Some(shell) = shell.upgrade() else { return };
                    shell.cleanup_all().await;
                }
            });
        }
    }
}

impl Engine {
    /// Whether the three newest user/assistant messages are all assistant responses that finished with `length`.
    fn output_limit_exhausted(&self, session_id: &str) -> anyhow::Result<bool> {
        let rows: Vec<(String, String, String)> = self.app.db.with(|c| {
            let mut s = c.prepare(
                "SELECT id, type, data FROM session_message WHERE session_id = ? AND type IN ('user', 'assistant') ORDER BY seq DESC LIMIT 3",
            )?;
            let mut rows: Vec<(String, String, String)> =
                s.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            oc_storage::stored::restore(c, &mut rows)?;
            Ok(rows)
        })?;
        let mut recent = Vec::with_capacity(rows.len());
        for (id, kind, data) in rows {
            recent.push(Message::from_row(&id, &kind, &data)?);
        }
        Ok(recent.len() == 3
            && recent.iter().all(|m| matches!(m, Message::Assistant(a) if a.finish == Some(oc_schema::types::FinishReason::Length))))
    }

    /// Whether the three newest user/assistant messages are all assistant responses that finished with
    /// `stop` and emitted no visible text or tool calls.
    fn empty_response_exhausted(&self, session_id: &str) -> anyhow::Result<bool> {
        let rows: Vec<(String, String, String)> = self.app.db.with(|c| {
            let mut s = c.prepare(
                "SELECT id, type, data FROM session_message WHERE session_id = ? AND type IN ('user', 'assistant') ORDER BY seq DESC LIMIT 3",
            )?;
            let mut rows: Vec<(String, String, String)> =
                s.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            oc_storage::stored::restore(c, &mut rows)?;
            Ok(rows)
        })?;
        let mut recent = Vec::with_capacity(rows.len());
        for (id, kind, data) in rows {
            recent.push(Message::from_row(&id, &kind, &data)?);
        }
        Ok(recent.len() == 3
            && recent.iter().all(|m| {
                matches!(m, Message::Assistant(a)
                    if a.finish == Some(oc_schema::types::FinishReason::Stop)
                        && !a.content.iter().any(|part| match part {
                            oc_schema::message::AssistantContent::Text { text, .. } => {
                                !text.trim().is_empty()
                            }
                            oc_schema::message::AssistantContent::Tool { .. } => true,
                            _ => false,
                        }))
            }))
    }
}

/// `SessionHistory.entriesForRunner`: messages from the latest completed compaction that `model` can replay.
mod check;

pub use check::CheckEnv;
use check::{ExecutionDriver, RunnerTools};

pub fn history_for_runner(
    bus: &Bus,
    session: &str,
    model: &ModelRef,
) -> anyhow::Result<Vec<Message>> {
    crate::history::load(bus.db(), session, crate::history::Boundary::Model(model))
}

/// `settleStaleCompactions` + `settleStaleToolCalls`
fn settle_stale(bus: &Bus, session: &str) -> anyhow::Result<()> {
    let msgs = bus.db().session_messages(session)?;
    for (_, m) in msgs.iter().rev() {
        if let Message::Compaction(c) = m
            && let CompactionStatus::Running { reason, .. } = &c.status
        {
            bus.commit_one(SessionEvent::CompactionFailed {
                session_id: session.into(),
                reason: *reason,
                error: SessionError::new("compaction.interrupted", "Compaction was interrupted"),
                input_id: Some(c.id.clone()),
                cost: None,
                tokens: None,
            })?;
        }
    }
    for (_, m) in &msgs {
        let Message::Assistant(a) = m else { continue };
        for item in &a.content {
            let oc_schema::message::AssistantContent::Tool {
                id,
                name,
                executed,
                state,
                ..
            } = item
            else {
                continue;
            };
            let metadata = match &**state {
                ToolState::Running { metadata, .. } => Some(metadata.clone()),
                ToolState::Streaming { .. } => None,
                _ => continue,
            };
            let child = (name == "subagent")
                .then(|| {
                    metadata
                        .as_ref()
                        .and_then(|m| m.get("sessionID"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .flatten();
            let message = match child {
                Some(c) => format!("Tool execution interrupted: {name} (sessionID: {c})"),
                None => format!("Tool execution interrupted: {name}"),
            };
            bus.commit_one(SessionEvent::ToolFailed {
                session_id: session.into(),
                assistant_message_id: a.id.clone(),
                id: id.clone(),
                error: SessionError::new("aborted", message),
                content: None,
                metadata: metadata.filter(|m| !m.is_empty()),
                executed: executed.unwrap_or(false),
                native: None,
            })?;
        }
    }
    Ok(())
}

/// The prompt-cache policy of a session model request (`SessionModelRequest.prepare`): `{ttl}` when the
/// provider or model settings set `cache.ttl`, else the protocol default.
pub(crate) fn request_cache(model: &oc_ai::catalog::ResolvedModel) -> Option<oc_ai::CachePolicy> {
    let ttl = model.cache_ttl()?;
    Some(oc_ai::CachePolicy::Object(oc_ai::CachePolicyObject {
        ttl: Some(ttl.to_string()),
        ..Default::default()
    }))
}

/// A tool definition as the model request carries it: `freeform` only when the model lists that format
/// (`SessionModelRequest.prepare`), so other models get the tool's JSON form.
pub(crate) fn request_tool(
    definition: oc_tools::ToolDefinition,
    supported: &[oc_schema::FreeformFormat],
) -> ToolDefinition {
    let freeform = definition
        .freeform
        .filter(|f| supported.contains(&f.format()));
    ToolDefinition::new(
        definition.name,
        definition.description,
        definition.input_schema,
    )
    .with_freeform(freeform)
}

#[cfg(test)]
mod freeform_tests;

#[cfg(test)]
mod registry_tests;
