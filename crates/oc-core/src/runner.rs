//! The session runner (`core/session/runner/llm.ts`, `context.ts`, `model-request.ts`) and the
//! execution driver (`core/session/execution.ts`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use tokio_util::sync::CancellationToken;

use oc_ai::types::{
    ContentPart, GenerationOptions, HttpOptions, Message as LlmMessage, ToolChoice, ToolDefinition,
    ToolEntry,
};
use oc_ai::{Client, LLMRequest};
use oc_schema::Message;
use oc_schema::event::{InterruptReason, SessionEvent};
use oc_schema::message::{CompactionStatus, ToolState};
use oc_schema::types::{Effect, Metadata, ModelRef, SessionError, SessionInfo};
use oc_tools::tool::{DefinitionContext, ToolConfig, ToolContext, ToolErrorKind};
use oc_tools::{Registry, Snapshot};

use crate::agent::{Agent, Agents};
use crate::app::App;
use crate::bus::{Bus, Durable1};
use crate::coordinator::{DrainError, Driver, Exit, Reason};
use crate::inbox::{self, Scope};
use crate::instructions::{self, Source};
use crate::location::Location;
use crate::models::Models;
use crate::permission::evaluate;
use crate::retry::{MAX_STEPS_PROMPT, Policy};
use crate::step::{self, Outcome, StepError, ToolCall, ToolRun, ToolRunner};

pub const CONTINUE_AFTER_OUTPUT_LIMIT: &str = "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, or repeat yourself. Break the remaining work into smaller pieces.";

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

    pub async fn location(&self, directory: &str) -> anyhow::Result<Arc<Location>> {
        // Equivalent placements (`/p/`, `/p//`) share one location (`LocationServiceMap.canonical`).
        let directory = &crate::location::canonical_directory(directory);
        if let Some(l) = self.locations.lock().get(directory).cloned() {
            return Ok(l);
        }
        // `FileSystem.node` refuses to build a Location for a directory that is gone (a session whose folder was
        // deleted still admits input since 2.2.7, and its execution then fails with this).
        if !std::path::Path::new(directory).is_dir() {
            // `LocationLifecycle` still builds alongside it and records the project's activity: the Location
            // resolves the project without persisting it, and an existing row is touched and announced.
            let project = crate::project::resolve(std::path::Path::new(directory)).await;
            let at = oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            };
            crate::project::activate(
                &self.app.bus,
                &self.app.project_activity,
                &project.id,
                Some(at),
            );
            anyhow::bail!("Directory not found: {directory}");
        }
        // The OpenCode Console plugin loads the workspace config before the location's config is first read.
        self.console_refresh(directory).await;
        let loc = Arc::new(
            Location::load_with(
                &self.app.global,
                &self.app.bus,
                std::path::Path::new(directory),
                self.app.wellknown.get().cloned(),
            )
            .await?,
        );
        loc.fetch_instructions(None).await;
        crate::reference::refresh(&self.app, crate::reference::list(&loc, &self.app.global));
        let (loc, inserted) = {
            let mut locations = self.locations.lock();
            // A concurrent load may have won; keep one location per key.
            match locations.get(directory) {
                Some(existing) => (existing.clone(), false),
                None => {
                    locations.insert(directory.to_string(), loc.clone());
                    (loc, true)
                }
            }
        };
        self.app.plugins.ensure(&loc);
        self.sync_home_memory(directory, &loc);
        // The goal plugin's activation pauses goals an earlier process left active.
        if inserted
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, crate::goal::PLUGIN_ID)
        {
            self.goal_scan();
        }
        self.watch(directory, &loc);
        self.console_watch(directory);
        self.console_skills(directory);
        // Part of the location's boot: its burst announces the artifact providers.
        self.console_features(directory, false).await;
        Ok(loc)
    }

    /// Start/stop the scoped `opencode.home-memory` task as activation/config changes.
    fn sync_home_memory(&self, directory: &str, location: &Arc<Location>) {
        let active = self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::home_memory::PLUGIN_ID)
            && crate::home_memory::layout(location, &self.app.global).is_some();
        let mut tasks = self.home_memories.lock();
        if !active {
            if let Some(task) = tasks.remove(directory) {
                task.abort();
            }
            return;
        }
        if tasks.contains_key(directory) {
            return;
        }
        if let Some(layout) = crate::home_memory::layout(location, &self.app.global)
            && let Err(error) = crate::home_memory::ensure(&layout)
        {
            tracing::warn!(%error, "failed to create home memory folders");
        }
        let app = self.app.clone();
        let location = location.clone();
        tasks.insert(
            directory.to_string(),
            tokio::spawn(crate::home_memory::run(app, location)),
        );
    }

    /// `OpencodePlugin.load` + `publish`: load the location's OpenCode Console config, store it as the location's
    /// integration document and offer the Console web search when the workspace selected it. True when the document
    /// changed (the location's config must reload).
    pub async fn console_refresh(&self, directory: &str) -> bool {
        let integrations = self.models.prepared_integrations(directory).await;
        let previous = crate::console_config::snapshot(directory);
        let user_agent = format!(
            "opencode/{}/{}/{}",
            oc_util::version::CHANNEL,
            self.app.version,
            oc_util::version::ARTIFACT
        );
        let http: Arc<dyn crate::usage_limits::Http> =
            Arc::new(crate::usage_limits::ReqwestHttp::default());
        let next = crate::console_config::load(&integrations, http, &user_agent, &previous).await;
        if let Some(websearch) = self.app.plugins.websearch_for(directory) {
            match (&next.connection, next.offers_websearch()) {
                (Some(connection), true) => {
                    websearch.add_provider(crate::console_config::websearch_provider_for(
                        integrations.clone(),
                        connection.clone(),
                    ))
                }
                _ => websearch.remove_provider(crate::console_config::WEBSEARCH_ID),
            }
        }
        crate::console_config::publish(directory, next)
    }

    /// `syncInstructionsAndSkills`: the workspace's skills download in the background, so startup and config
    /// changes never wait on them; the current ones stay until the download replaces them. A newer download
    /// replaces one still in flight. Skills apply only while the location holds the Console document unchanged
    /// (managed `integration.use: deny` withholds them).
    fn console_skills(&self, directory: &str) {
        let snapshot = crate::console_config::snapshot(directory);
        let entries = self
            .locations
            .lock()
            .get(directory)
            .map(|l| l.entries.clone());
        let allowed = entries.is_some_and(|entries| snapshot.allowed(&entries));
        let me = self.me.clone();
        let key = directory.to_string();
        let task = tokio::spawn(async move {
            let Some(engine) = me.upgrade() else { return };
            let changed = match (&snapshot.connection, allowed) {
                (Some(connection), true) => {
                    let integrations = engine.models.prepared_integrations(&key).await;
                    match crate::console_config::load_skills(
                        &integrations,
                        connection,
                        &snapshot.skills,
                    )
                    .await
                    {
                        Some(items) => {
                            crate::console_config::set_skills(&key, snapshot.owner(), items)
                        }
                        // A failed load keeps the skills already shown.
                        None => false,
                    }
                }
                _ => crate::console_config::clear_skills(&key),
            };
            if changed && engine.app.plugins.domain_changed(&key, "skill").await {
                engine.app.bus.publish(
                    "skill.updated",
                    serde_json::json!({}),
                    Some(oc_schema::types::LocationRef {
                        directory: key,
                        workspace_id: None,
                    }),
                );
            }
        });
        if let Some(previous) = self
            .console_skill_downloads
            .lock()
            .insert(directory.to_string(), task)
        {
            previous.abort();
        }
    }

    /// `syncWatches` and `artifacts.sync`: the Console's event watches run while the location holds the Console
    /// document unchanged, the config says the workspace has watches and the `console_watches` flag is on; the
    /// `console` artifact provider is offered while the config says the member may share artifacts (and promises
    /// comment wakes while watches run). Both stop when that no longer holds. `announce`: a change of the artifact
    /// providers announces itself (`artifact.updated`); a booting location's burst announces them instead.
    async fn console_features(&self, directory: &str, announce: bool) {
        use crate::console_config::{self, PLUGIN_ID};
        let snapshot = console_config::snapshot(directory);
        let Some(location) = self.locations.lock().get(directory).cloned() else {
            return;
        };
        let allowed = self.app.plugins.builtin_enabled(directory, PLUGIN_ID)
            && snapshot.allowed(&location.entries);
        let watching = allowed
            && snapshot.watches
            && oc_config::flag::enabled(&location.entries, "console_watches");
        let user_agent = format!(
            "opencode/{}/{}/{}",
            oc_util::version::CHANNEL,
            self.app.version,
            oc_util::version::ARTIFACT
        );
        let connection = snapshot.connection.clone().filter(|_| allowed);
        // Signed out, or the Console document withheld: nothing runs, and no credential is looked up.
        if connection.is_none()
            && !crate::console_watches::active(directory)
            && crate::console_artifacts::offered(directory).is_none()
        {
            return;
        }
        let integrations = self.models.prepared_integrations(directory).await;
        match (watching, &connection) {
            (true, Some(connection)) => match self.console_of(&integrations, connection).await {
                Ok(console) => {
                    let host = crate::console_watches::AppHost::new(&self.app, user_agent.clone());
                    crate::console_watches::sync(directory, console, host);
                }
                Err(cause) => tracing::warn!(%cause, "failed to start Console event watches"),
            },
            _ => {
                let host = crate::console_watches::AppHost::new(&self.app, user_agent.clone());
                crate::console_watches::sync(directory, None, host);
            }
        }
        let offered = connection
            .filter(|_| allowed && snapshot.artifacts)
            .map(|connection| crate::console_artifacts::Current {
                connection,
                wakes: watching,
                integrations: integrations.clone(),
                user_agent,
            });
        if crate::console_artifacts::sync(directory, offered)
            && announce
            && self.app.plugins.domain_changed(directory, "artifact").await
        {
            let at = oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            };
            self.app
                .bus
                .publish("artifact.updated", serde_json::json!({}), Some(at));
        }
    }

    /// The Console workspace a connection signed in to, for its event watches: `None` when the connection has no
    /// credential of its own. Every request resolves the credential again, so a refreshed token is the one sent.
    async fn console_of(
        &self,
        integrations: &Arc<oc_ai::credentials::integration::Integrations>,
        connection: &oc_ai::credentials::integration::ConnectionInfo,
    ) -> Result<Option<crate::console_watches::Console>, String> {
        use oc_ai::credentials::CredentialValue;
        use oc_ai::credentials::flows::console::{credential_headers, server_url};
        let credential = integrations
            .resolve(connection)
            .await
            .map_err(|e| e.to_string())?;
        let credential = match credential {
            Some(c) if !matches!(c, CredentialValue::External { .. }) => c,
            _ => return Ok(None),
        };
        let server = oc_tools::websearch::normalize_server(&server_url(&credential))?;
        let key = crate::console_config::workspace_key(connection, &credential);
        let (integrations, connection) = (integrations.clone(), connection.clone());
        let headers: crate::console_watches::HeadersFn = Arc::new(move || {
            let (integrations, connection) = (integrations.clone(), connection.clone());
            Box::pin(async move {
                match integrations
                    .resolve(&connection)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    Some(c) if !matches!(c, CredentialValue::External { .. }) => {
                        Ok(credential_headers(&c))
                    }
                    _ => Err("OpenCode Console is not connected".to_string()),
                }
            })
        });
        Ok(Some(crate::console_watches::Console {
            key,
            server,
            headers,
        }))
    }

    /// Check the Console config again every minute while signed in, and on every `credential.switched` for
    /// `opencode`; a changed document reloads the location's config.
    fn console_watch(&self, directory: &str) {
        let mut consoles = self.consoles.lock();
        if consoles.contains_key(directory) {
            return;
        }
        let mut events = self.app.bus.subscribe();
        let me = self.me.clone();
        let key = directory.to_string();
        consoles.insert(
            directory.to_string(),
            tokio::spawn(async move {
                loop {
                    let connected = crate::console_config::snapshot(&key).connection.is_some();
                    tokio::select! {
                        _ = tokio::time::sleep(crate::console_config::POLL), if connected => {}
                        event = events.recv() => match event {
                            Ok(event)
                                if event.kind == "credential.switched"
                                    && event.data.get("integrationID").and_then(serde_json::Value::as_str) == Some(crate::console_config::INTEGRATION_ID) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                            _ => continue,
                        },
                    }
                    let Some(engine) = me.upgrade() else { return };
                    let reloaded = engine.console_refresh(&key).await;
                    if reloaded && let Err(error) = engine.reload_location(&key).await {
                        tracing::error!(directory = %key, error = %error, "failed to reload config");
                    }
                    engine.console_skills(&key);
                    // A changed document reloads the location, whose plugins announce their artifact providers again.
                    engine.console_features(&key, !reloaded).await;
                }
            }),
        );
    }

    /// Watch the location's config sources; changes (debounced) reload it.
    fn watch(&self, directory: &str, location: &Location) {
        if oc_config::discovery::filewatcher_disabled()
            || self.watches.lock().contains_key(directory)
        {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut watch = match crate::config_watch::ConfigWatch::new(tx) {
            Ok(w) => w,
            Err(error) => {
                tracing::warn!(error = %error, "config watcher unavailable");
                return;
            }
        };
        watch.reconcile(location.sources.watch_plan(), location.inputs.clone());
        let me = self.me.clone();
        let key = directory.to_string();
        let handle = tokio::spawn(async move {
            while crate::config_watch::debounced(&mut rx).await.is_some() {
                let Some(engine) = me.upgrade() else { break };
                match engine.reload_location(&key).await {
                    Ok(location) => {
                        watch.reconcile(location.sources.watch_plan(), location.inputs.clone())
                    }
                    Err(error) => {
                        tracing::error!(directory = %key, error = %error, "failed to reload config")
                    }
                }
            }
        });
        self.watches.lock().insert(directory.to_string(), handle);
    }

    /// A location scope closed (`location.shutdown`): reject its pending permissions, cancel its forms (including
    /// MCP elicitations of its servers), shut its MCP servers down and drop the cached location.
    pub async fn close_location(&self, directory: &str) {
        let directory = crate::location::canonical_directory(directory);
        let directory = directory.as_str();
        let location = self.locations.lock().remove(directory);
        // Mark it closed before rejecting its interactions, so a step whose permission ask or question is
        // cancelled here sees the shutdown (and continues on a fresh load) rather than a user decline.
        if let Some(l) = &location {
            l.mark_closed();
        }
        if let Some(handle) = self.watches.lock().remove(directory) {
            handle.abort();
        }
        if let Some(handle) = self.consoles.lock().remove(directory) {
            handle.abort();
        }
        if let Some(handle) = self.home_memories.lock().remove(directory) {
            handle.abort();
        }
        crate::console_config::forget(directory);
        crate::console_artifacts::sync(directory, None);
        crate::console_watches::sync(
            directory,
            None,
            crate::console_watches::AppHost::new(&self.app, String::new()),
        );
        let canonical = location
            .as_ref()
            .map(|l| l.directory.display().to_string())
            .unwrap_or_else(|| directory.to_string());
        let in_location = |session: &str| {
            self.app.sessions.get(session).is_ok_and(|s| {
                let at = crate::location::canonical_directory(&s.location.directory);
                at == directory || s.location.directory == canonical
            })
        };
        self.app.permissions.reject_where(in_location);
        self.app.forms.cancel_where(in_location);
        self.cancel_precomputed(in_location);
        self.app.model_transport.close_where(in_location);
        let mcp = self.mcps.lock().await.remove(&canonical);
        if let Some(mcp) = mcp {
            mcp.shutdown().await;
        }
        self.app.plugins.close(directory).await;
        self.models.close_location(directory);
    }

    /// `Config.reload()`: re-run discovery and load; when the entries or compatibility roots changed, replace the
    /// cached location, reconfigure its MCP servers and publish `config.updated`.
    /// Keys of the loaded locations.
    pub fn loaded_locations(&self) -> Vec<String> {
        self.locations.lock().keys().cloned().collect()
    }

    pub async fn reload_location(&self, directory: &str) -> anyhow::Result<Arc<Location>> {
        let previous = self.locations.lock().get(directory).cloned();
        let next = Location::load_with(
            &self.app.global,
            &self.app.bus,
            std::path::Path::new(directory),
            self.app.wellknown.get().cloned(),
        )
        .await?;
        if let Some(previous) = &previous
            && previous.entries == next.entries
            && previous.sources.compatibility() == next.sources.compatibility()
        {
            return Ok(previous.clone());
        }
        let next = Arc::new(next);
        // Configured instruction URLs are fetched again on every config update.
        next.fetch_instructions(previous.as_deref()).await;
        crate::reference::refresh(&self.app, crate::reference::list(&next, &self.app.global));
        self.locations
            .lock()
            .insert(directory.to_string(), next.clone());
        self.app.plugins.ensure_reload(&next);
        self.sync_home_memory(directory, &next);
        let key = next.directory.display().to_string();
        let mcp = self.mcps.lock().await.get(&key).cloned();
        if let Some(mcp) = mcp {
            mcp.set_servers(crate::mcp::servers(&self.app.plugins, &next).await)
                .await;
        }
        self.app.bus.publish(
            "config.updated",
            serde_json::json!({}),
            Some(oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            }),
        );
        Ok(next)
    }

    /// The MCP manager for a location (started lazily, events forwarded to the bus).
    pub async fn mcp(&self, location: &Location) -> Arc<oc_mcp::manager::McpManager> {
        let key = location.directory.display().to_string();
        let mut mcps = self.mcps.lock().await;
        if let Some(m) = mcps.get(&key) {
            return m.clone();
        }
        // The manager publishes on the bus as it goes, like upstream's MCP service, so its startup
        // statuses come before what the location boot publishes next.
        let bus = self.app.bus.clone();
        let loc = oc_schema::types::LocationRef {
            directory: key.clone(),
            workspace_id: None,
        };
        let sink: oc_mcp::manager::EventSink = Arc::new(move |ev: &oc_mcp::types::McpEvent| {
            bus.publish(ev.event_type(), ev.payload(), Some(loc.clone()));
        });
        let m = crate::mcp::manager(
            self.models.credential_store(),
            self.app.global.locks(),
            &self.app.forms,
            location,
            &self.app.version,
            &self.app.plugins,
            &self.app.mcp_pool,
            sink,
        )
        .await;
        // `Credential.Event.Switched` for a server's integration (an OAuth login through the
        // integration API) brings that server back online with the new credential.
        let mut events = self.app.bus.subscribe();
        let manager = Arc::downgrade(&m);
        tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };
                if event.kind != "credential.switched" {
                    continue;
                }
                let Some(id) = event
                    .data
                    .get("integrationID")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                if manager
                    .servers()
                    .iter()
                    .any(|s| s.integration_id.as_deref() == Some(id))
                {
                    manager.credential_switched(id).await;
                }
            }
        });
        mcps.insert(key, m.clone());
        m
    }

    /// Git snapshots for a session location (`Snapshot` service), honoring `snapshots: false`.
    pub fn snapshotter(&self, loaded: &Loaded) -> Option<Arc<dyn step::Snapshotter>> {
        if oc_config::fold::snapshots(&loaded.sel.location.entries) == Some(false) {
            return None;
        }
        let project = &loaded.sel.location.project;
        if !matches!(project.vcs, Some(crate::project::Vcs::Git { .. })) {
            return None;
        }
        let dir = loaded.sel.session.location.directory.clone();
        let snaps = self
            .snapshots
            .lock()
            .entry(dir.clone())
            .or_insert_with(|| {
                Arc::new(oc_git::Snapshots::new(
                    oc_git::Git::new(),
                    oc_git::snapshot::SnapshotLocation {
                        data: self.app.global.data.clone(),
                        project_id: project.id.clone(),
                        project_directory: project.directory.clone(),
                        directory: PathBuf::from(&dir),
                        vcs: Some("git".into()),
                    },
                ))
            })
            .clone();
        Some(Arc::new(GitSnapshots(snaps)))
    }

    pub fn invalidate_locations(&self) {
        self.locations.lock().clear();
    }

    /// `context.select`
    pub async fn select(&self, session_id: &str) -> anyhow::Result<Selected> {
        let session = self.app.sessions.get(session_id)?;
        let location = self.location(&session.location.directory).await?;
        self.app.plugins.await_activation(&location.key).await;
        let agents = self
            .app
            .plugins
            .agents(&location, &self.app.global.home)
            .await;
        *self.app.agents.write() = agents.clone();
        let agent_id = session.agent.clone();
        let agent = agents
            .select(agent_id.as_deref())
            .cloned()
            .ok_or_else(|| agent_not_found(agent_id.as_deref().unwrap_or("build")))?;
        let mut permissions = crate::permission::merge(&[
            &agent.permissions,
            session.permissions.as_deref().unwrap_or(&[]),
        ]);
        let structured_schema = session
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(crate::codemode_agents::METADATA_KEY))
            .filter(|marker| {
                marker.get("childID").and_then(serde_json::Value::as_str) == Some(session_id)
            })
            .filter(|marker| {
                marker
                    .get("structured")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
            })
            .and_then(|marker| marker.get("schema").cloned());
        if structured_schema.is_some()
            && oc_config::flag::enabled(&location.entries, "codemode_agents")
        {
            permissions.push(oc_schema::types::PermissionRule {
                action: crate::codemode_agents::OUTPUT_TOOL.into(),
                resource: "*".into(),
                effect: Effect::Allow,
            });
        }
        let mcp = self.mcp(&location).await;
        // `mcpTools.flush`: give servers still connecting up to 2 s from when they began, then list what is connected.
        mcp.flush().await;
        let listed_mcp_skills = mcp.skills().await;
        let (registered_mcp_skills, mcp_skill_entries) =
            crate::mcp_skills::register(&listed_mcp_skills);
        let skill_servers: std::collections::HashSet<String> = mcp_skill_entries
            .values()
            .map(|skill| skill.server.clone())
            .collect();
        let registry = self
            .artifact_registry(&location, self.base_registry(&location, &mcp).await)
            .await;
        let mut registry = self.post_registry(
            &location.key,
            self.app.plugins.tools(&location.key, registry).await,
        );
        if let Some(schema) = structured_schema
            && oc_config::flag::enabled(&location.entries, "codemode_agents")
        {
            let _ = registry.add(crate::codemode_agents::structured_output_tool(schema));
        }
        let snapshot = registry.snapshot(&permissions);
        let mut skills = self
            .app
            .plugins
            .skills(&location, &self.app.global, &self.app.version)
            .await;
        for skill in registered_mcp_skills {
            crate::skills::add(&mut skills, skill);
        }
        let policy = crate::policy::statements(&location.entries);
        skills.retain(|skill| crate::policy::skill_allowed(&policy, &skill.id));
        let mut sources = self.sources(&session, &location, &permissions, &skills)?;
        // Last: agent instructions change on agent switches, preserving the cacheable prefix above them.
        sources.push(instructions::agent_source(&agent));
        // MCP guidance comes first ("most to least shared").
        let mcp_instructions: Vec<_> = mcp
            .instructions()
            .into_iter()
            .filter(|i| !skill_servers.contains(&i.0))
            .collect();
        let summaries = instructions::mcp_summaries(mcp_instructions, &mcp.tools(), &permissions);
        sources.insert(0, instructions::mcp_source(summaries));
        let references = self
            .app
            .plugins
            .references(&location, &self.app.global)
            .await;
        sources.insert(1, crate::reference::source(&references));
        // CodeMode catalog is the most shared source.
        sources.insert(0, crate::codemode::instruction_source(&snapshot));
        sources.insert(
            1,
            crate::codemode_agents::instruction_source(oc_config::flag::enabled(
                &location.entries,
                "codemode_agents",
            )),
        );
        Ok(Selected {
            session,
            location,
            agents,
            agent,
            permissions,
            snapshot,
            sources: Arc::new(sources),
            skills,
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(mcp_skill_entries)),
            mcp,
        })
    }

    /// The tools the `post` built-in plugins register after the configured plugins' transforms: the
    /// browser plugin's `browser.*` tools.
    pub fn post_registry(&self, key: &str, mut registry: Registry) -> Registry {
        if self
            .app
            .plugins
            .builtin_enabled(key, crate::browser::PLUGIN_ID)
        {
            crate::browser::tools::register(&mut registry, &self.app.plugins.browsers, key);
        }
        registry
    }

    /// `registry` with the `opencode.tool.artifact` tools where `experimental.artifacts` is on (their
    /// description names the location's artifact providers, which plugins transform).
    pub async fn artifact_registry(
        &self,
        location: &Arc<Location>,
        mut registry: Registry,
    ) -> Registry {
        if !self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::artifact::tools::PLUGIN_ID)
        {
            return registry;
        }
        let tools = crate::artifact::tools::tools(&self.app, location).await;
        crate::artifact::tools::insert(&mut registry, tools);
        registry
    }

    /// The native tool registry of a location: built-ins plus its MCP tools.
    pub async fn base_registry(
        &self,
        location: &Location,
        mcp: &Arc<oc_mcp::manager::McpManager>,
    ) -> Registry {
        let key = location.key.as_str();
        let mut registry = self.registry.clone();
        // `opencode.tool.todo` adds `todowrite` only while the `todo` flag is on (`Flag.enabled("todo")`).
        if !oc_config::flag::enabled(&location.entries, "todo") {
            registry.remove(oc_tools::tools::todo::NAME);
        }
        // `opencode.tool.cd` adds `cd` only while the `machines` flag is on (`Flag.enabled("machines")`).
        let machines_enabled = oc_config::flag::enabled(&location.entries, "machines");
        if !machines_enabled {
            registry.remove(oc_tools::tools::cd::NAME);
        }
        crate::machine::tools::register(
            &mut registry,
            self.app.machines.clone(),
            machines_enabled
                && self
                    .app
                    .plugins
                    .builtin_enabled(&location.key, "opencode.tool.machine"),
        );
        // `opencode.tool.image-generate` registers its tool only while an image model is available. It is on by
        // default; `experimental.image_generate: false` is still honored for configs from when it was opt-in.
        let catalog = self
            .models
            .catalog_at(&location.entries, Some(key))
            .await
            .ok();
        let image_models = catalog
            .as_ref()
            .is_some_and(|c| !c.available_models_of(&["image".to_string()]).is_empty());
        let image_off = matches!(
            oc_config::fold::image_generate(&location.entries),
            Some(oc_config::schema::ImageGenerate::Enabled(false))
        );
        if !image_models || image_off {
            registry.remove(oc_tools::tools::image_generate::NAME);
        }
        // `opencode.tool.video-generate` registers its tool only while a video model is available and
        // `experimental.video_generate` is not explicitly `false`.
        let video_models = catalog
            .as_ref()
            .is_some_and(|c| !c.available_models_of(&["video".to_string()]).is_empty());
        let video_off = matches!(
            oc_config::fold::video_generate(&location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        );
        if !video_models || video_off {
            registry.remove(oc_tools::tools::video_generate::NAME);
        }
        // Built-in tool plugins removed by configuration (`-opencode.tool.read`, `-*`, ...).
        if let Some(enabled) = self.app.plugins.enabled(key) {
            for (id, tool) in registry.list() {
                if crate::plugins::tool_plugin(tool.as_ref())
                    .is_some_and(|p| !enabled.iter().any(|e| e == p))
                {
                    registry.remove(&id);
                }
            }
        }
        // `experimental.full_codemode` (off in releases unless turned on): shell, read, edit, write, patch and
        // websearch register as Code Mode tools, and grep, glob and webfetch don't register at all.
        if full_codemode(&location.entries) {
            for (id, tool) in registry.list() {
                if oc_tools::tools::code_mode::HIDDEN.contains(&id.as_str())
                    && tool.options().namespace.is_none()
                {
                    registry.remove(&id);
                } else if let Some(variant) = oc_tools::tools::code_mode::variant(&tool) {
                    let _ = registry.add(variant);
                }
            }
        }
        // v2.4.2 (`core/src/tool/plugin/mcp-events.ts`): registers only `list_mcp_events` (not `watch_mcp_event`).
        if self
            .app
            .plugins
            .enabled(key)
            .is_none_or(|enabled| enabled.iter().any(|e| e == crate::mcp_events::PLUGIN_ID))
        {
            let tool: Arc<dyn oc_tools::Tool> = crate::mcp_events::ListMcpEvents::new(mcp.clone());
            crate::plugins::insert_tools(&mut registry, crate::mcp_events::PLUGIN_ID, vec![tool]);
        }
        // `opencode.tool.automation` adds its tools only while automations are enabled.
        if crate::automation::settings_of(&location.entries).enabled
            && self
                .app
                .plugins
                .enabled(key)
                .is_none_or(|enabled| enabled.iter().any(|e| e == crate::automation::PLUGIN_ID))
        {
            let _ = registry.namespace(crate::automation::tools::namespace());
            crate::plugins::insert_tools(
                &mut registry,
                crate::automation::PLUGIN_ID,
                crate::automation::tools::tools(&self.automations),
            );
        }
        // `opencode.tool.classify` is added only while at least one decision model is available. The snapshot is
        // rebuilt as the model catalog changes, so the Code Mode tool appears/disappears with provider availability.
        let decision_models = self.app.plugins.catalog(key).is_some_and(|catalog| {
            !catalog
                .available_models_of(&["decision".to_string()])
                .is_empty()
        });
        if decision_models
            && self.app.plugins.enabled(key).is_none_or(|enabled| {
                enabled
                    .iter()
                    .any(|e| e == oc_tools::tools::classify::PLUGIN)
            })
        {
            crate::plugins::insert_tools(
                &mut registry,
                oc_tools::tools::classify::PLUGIN,
                vec![Arc::new(oc_tools::tools::classify::ClassifyTool)],
            );
        }
        // `opencode.session.interrupt` is a Code Mode-only tool, but v2.4.6 exposes it without
        // requiring the experimental full Code Mode shell/tool bundle.
        if self.app.plugins.enabled(key).is_none_or(|enabled| {
            enabled
                .iter()
                .any(|e| e == oc_tools::tools::session_interrupt::PLUGIN)
        }) {
            crate::plugins::insert_tools(
                &mut registry,
                oc_tools::tools::session_interrupt::PLUGIN,
                vec![Arc::new(
                    oc_tools::tools::session_interrupt::SessionInterruptTool,
                )],
            );
        }
        // Session search/read use the v2.4.2 FTS index and are exposed only while sqlite_fts is enabled.
        if oc_config::flag::enabled(&location.entries, "sqlite_fts")
            && self.app.plugins.enabled(key).is_none_or(|enabled| {
                enabled
                    .iter()
                    .any(|e| e == oc_tools::tools::session_search::PLUGIN)
            })
        {
            crate::plugins::insert_tools(
                &mut registry,
                oc_tools::tools::session_search::PLUGIN,
                oc_tools::tools::session_search::tools(),
            );
        }
        // The OpenCode Console plugin's `console_watch` tools, while the location watches (`opencode-watches.ts`).
        if let Some((namespace, tools)) = crate::console_watches::tools(key) {
            // The provider plugins register before every tool plugin, whose namespaces follow.
            let _ = registry.insert_namespace(0, namespace);
            crate::plugins::insert_tools(&mut registry, crate::console_config::PLUGIN_ID, tools);
        }
        for tool in self.extra_tools.lock().iter() {
            let _ = registry.add(tool.clone());
        }
        for t in mcp.registered_tools() {
            let _ = registry.add(Arc::new(oc_tools::tools::mcp::McpTool::new(
                oc_tools::tools::mcp::McpToolInfo {
                    server: t.server.clone(),
                    name: t.name.clone(),
                    description: t.description.clone(),
                    input_schema: t.input_schema.clone(),
                    output_schema: t.output_schema.clone(),
                    codemode: t.codemode != Some(false),
                },
            )));
        }
        registry
    }

    fn sources(
        &self,
        session: &SessionInfo,
        location: &Location,
        permissions: &[oc_schema::types::PermissionRule],
        all_skills: &[oc_config::sources::Skill],
    ) -> anyhow::Result<Vec<Source>> {
        let g = &self.app.global;
        let skills: Vec<instructions::SkillSummary> = all_skills
            .iter()
            .filter(|s| evaluate("skill", &s.id, permissions).effect != Effect::Deny)
            .filter(|s| s.autoinvoke != Some(false))
            .filter_map(|s| {
                Some(instructions::SkillSummary {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    description: s.description.clone()?,
                })
            })
            .collect();
        let configured = crate::discovery::configured_sources(&location.entries);
        let remote = location.remote_instructions.lock().clone();
        // The OpenCode Console plugin's workspace instructions (a provider plugin, so its files come before the
        // instruction config plugin's), while the location holds the Console document unchanged.
        let console = crate::console_config::snapshot(&location.key);
        let console = if self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::console_config::PLUGIN_ID)
            && console.allowed(&location.entries)
        {
            console.instruction_files()
        } else {
            vec![]
        };
        let discovery = if self
            .app
            .plugins
            .builtin_enabled(&location.key, "opencode.config.instruction")
        {
            crate::discovery::discover(&crate::discovery::DiscoveryInput {
                directory: std::path::Path::new(&session.location.directory),
                project_directory: &location.project.canonical,
                home: &g.home,
                global_config: &g.config,
                project: oc_config::discovery::Options::from_env().project != Some(false),
                global: true,
                claude: oc_config::discovery::instructions_claude(),
                instructions: &configured,
                remote: &remote,
            })
        } else {
            Some(vec![])
        };
        let discovery = discovery.map(|files| console.into_iter().chain(files).collect());
        let stored_cwd = if oc_config::flag::enabled(&location.entries, "machines") {
            self.app.db.session_cwd_get(&session.id)?
        } else {
            None
        };
        let cwd = stored_cwd.as_ref().map(|cwd| {
            let remote = cwd.environment.id != "local";
            instructions::CwdDescription {
                path: if remote {
                    format!("{}:{}", cwd.environment.id, cwd.absolute)
                } else {
                    cwd.absolute.clone()
                },
                machine: remote.then(|| cwd.environment.id.clone()),
            }
        });
        let had_cwd_instructions = self.app.db.with(|c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT current_values FROM instruction_state WHERE session_id = ?",
                    [&session.id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>(
                raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| {
                        v.as_object()
                            .map(|o| o.contains_key("core/cwd-instructions"))
                    })
                    .unwrap_or(false),
            )
        })?;
        let machine_names = oc_config::flag::enabled(&location.entries, "machines").then(|| {
            self.app
                .machines
                .list()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        });
        let mut list = vec![
            instructions::skill_source(skills),
            instructions::machine_source_for(machine_names),
            instructions::discovery_source(discovery),
            instructions::date_source(),
            instructions::environment_source_with_cwd(
                &session.location.directory,
                &location.project.canonical.display().to_string(),
                matches!(location.project.vcs, Some(crate::project::Vcs::Git { .. })),
                &g.tmp.display().to_string(),
                cwd.as_ref(),
            ),
            instructions::cwd_instructions_source(
                cwd.as_ref(),
                std::path::Path::new(&session.location.directory),
                &location.project.canonical,
                oc_config::discovery::Options::from_env().project != Some(false),
                oc_config::discovery::instructions_claude(),
                had_cwd_instructions,
            ),
        ];
        let entries: Vec<(String, Option<String>)> = self.app.db.with(|c| {
            let mut s = c.prepare(
                "SELECT key, value FROM instruction_entry WHERE session_id = ? ORDER BY key",
            )?;

            s.query_map([&session.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })?;
        for (key, value) in entries {
            list.push(instructions::entry_source(
                &key,
                value.and_then(|v| serde_json::from_str(&v).ok()),
            ));
        }
        Ok(list)
    }

    /// `context.load`
    pub async fn load(&self, sel: Selected) -> anyhow::Result<Loaded> {
        self.load_for(sel, crate::plugin_request::Kind::Primary)
            .await
    }

    /// `context.load` with the model resolved for a request of `kind` (`resolveModel(session, {kind, agent})`).
    pub async fn load_for(
        &self,
        sel: Selected,
        kind: crate::plugin_request::Kind,
    ) -> anyhow::Result<Loaded> {
        let catalog = self
            .models
            .catalog_at(&sel.location.entries, Some(&sel.location.key))
            .await?;
        let config_model = oc_config::fold::model(&sel.location.entries).map(|m| ModelRef {
            id: m.model.clone(),
            provider_id: m.provider_id.clone(),
            variant: m.variant.clone(),
        });
        // A session without a model of its own stays on the model its last step ran on, before the server default
        // (upstream `store.lastModel` in `runner/model.ts`).
        let ran = self
            .app
            .db
            .with(|c| crate::session::Sessions::last_model(c, &sel.session.id))?;
        let session_model = sel
            .session
            .model
            .clone()
            .or_else(|| agent_model(&catalog, &sel.agent))
            .or(ran);
        let resolved = self
            .models
            .resolve_for_session(
                Some(&sel.location.key),
                &catalog,
                &sel.session.id,
                session_model.as_ref(),
                config_model.as_ref(),
                kind,
                &sel.agent.id,
            )
            .await
            .map_err(|e| {
                crate::errors::StepFailed(SessionError::new("provider.no-route", e.to_string()))
            })?;
        let mut messages =
            history_for_runner(&self.app.bus, &sel.session.id, &resolved.model_ref())?;
        // Empty-REPL notice (upstream runner/llm.ts:260-270): when history says a
        // REPL should exist but the persisted snapshot is gone/mismatched, tell
        // the model once (synthetic repl-reset) and reload the context.
        let repl_armed = flag_enabled_full_and_repl(&sel.location.entries);
        if repl_armed
            && crate::codemode::codemode_repl::needs_empty_notice(&messages)
            && self.repl.is_empty(
                &sel.session.id,
                &crate::codemode::codemode_repl::mode_key(oc_config::flag::enabled(
                    &sel.location.entries,
                    "codemode_agents",
                )),
            )
        {
            let mut meta = oc_schema::types::Metadata::new();
            meta.insert(
                "notice".into(),
                serde_json::Value::String(crate::codemode::codemode_repl::NOTICE_KIND.into()),
            );
            self.app.bus.commit_one(SessionEvent::Synthetic {
                session_id: sel.session.id.clone(),
                text: crate::codemode::codemode_repl::EMPTY_NOTICE.into(),
                description: Some("Code Mode REPL reset".into()),
                metadata: Some(meta),
            })?;
            messages = history_for_runner(&self.app.bus, &sel.session.id, &resolved.model_ref())?;
        }
        let rendered =
            crate::instruction_state::initial_keyed(&self.app.bus, &sel.session.id, &sel.sources)?;
        let initial = crate::instructions::join(&rendered);
        let websearch_disabled = self.websearch_disabled(&sel).await;
        let mut sel = sel;
        // `modelTools` (`tool/model-policy.ts`, 2.4.1): the tools the session's model doesn't get leave the request's
        // snapshot, so they are neither offered, counted nor run.
        let hidden = model_hidden_tools(&resolved.model, websearch_disabled);
        sel.snapshot
            .direct
            .retain(|(name, _)| !hidden.contains(&name.as_str()));
        sel.snapshot
            .codemode
            .retain(|(name, _)| !hidden.contains(&name.as_str()));
        Ok(Loaded {
            sel,
            resolved,
            messages,
            initial,
            rendered,
            websearch_disabled,
        })
    }

    /// `opencode.tool.websearch`'s hook: `websearch.default()` fails with `WebSearch.Disabled`, or there are no
    /// providers (policy can remove every one, and the model shouldn't be offered a tool that can't search).
    async fn websearch_disabled(&self, sel: &Selected) -> bool {
        let Some(websearch) = self.app.plugins.websearch_for(&sel.location.key) else {
            return false;
        };
        if let Some(selection) = crate::plugins::config_websearch_selection(&sel.location.entries) {
            websearch.set_config_selection(Some(selection));
        }
        matches!(
            websearch.default_provider().await,
            Err(oc_tools::websearch::WebSearchError::Disabled)
        ) || websearch.providers().await.is_empty()
    }

    async fn prepare_context(&self, session_id: &str) -> anyhow::Result<Selected> {
        let sel = self.select(session_id).await?;
        crate::instruction_state::prepare(&self.app.bus, &sel.sources, session_id)?;
        Ok(sel)
    }

    fn definition_context(&self, loaded: &Loaded) -> DefinitionContext {
        let subagents: Vec<oc_tools::tool::SubagentSummary> = loaded
            .sel
            .agents
            .items
            .values()
            .filter(|a| a.mode != crate::agent::Mode::Primary && !a.hidden)
            .filter(|a| {
                evaluate("subagent", &a.id, &loaded.sel.agent.permissions).effect != Effect::Deny
            })
            .map(|a| oc_tools::tool::SubagentSummary {
                id: a.id.clone(),
                description: a.description.clone(),
            })
            .collect();
        DefinitionContext {
            model_id: Some(loaded.resolved.model.id.clone()),
            api_model_id: Some(loaded.resolved.model.model_id.clone()),
            // The shell tool always describes the compatible shell (core/src/tool/plugin/shell.ts context
            // hook: `description(ShellSelect.name(compatibleShell))`), not only a configured one.
            shell: Some(oc_tools::shell::select::resolve(
                oc_tools::shell::select::Priority::Compat,
                oc_config::fold::shell(&loaded.sel.location.entries),
                Some(&self.app.global.bin),
            )),
            subagents: Some(subagents),
            websearch_disabled: loaded.websearch_disabled,
        }
    }

    /// The tool definitions `estimatePrompt` counts: the snapshot's (`context.tools.definitions`, which the model's
    /// tool policy already narrowed: the `patch` / `edit` + `write` choice and an unavailable web search), as
    /// registered, before the session hooks that describe them for a request (the shell's name, the subagent list),
    /// then `execute`.
    pub fn estimate_tools(&self, loaded: &Loaded) -> Vec<ToolEntry> {
        let snapshot = &loaded.sel.snapshot;
        // Snapshot-basis definitions (upstream `sel.tools.definitions`): built at
        // select time with the shell resolved, but without the per-request subagent
        // list or model id the wire request adds.
        let mut ctx = self.definition_context(loaded);
        ctx.subagents = None;
        ctx.model_id = None;
        ctx.api_model_id = None;
        snapshot
            .definitions(
                &ctx,
                crate::codemode::execute_definition_for(
                    snapshot,
                    full_codemode(&loaded.sel.location.entries),
                    flag_enabled_full_and_repl(&loaded.sel.location.entries),
                ),
            )
            .into_iter()
            .map(|d| {
                ToolEntry::Tool(Box::new(ToolDefinition::new(
                    d.name,
                    d.description,
                    d.input_schema,
                )))
            })
            .collect()
    }

    /// Build the primary request (`baseTranscript` + `request.primary`).
    pub fn request(&self, loaded: &Loaded, step_limit: bool) -> (LLMRequest, Vec<String>) {
        let ctx = self.definition_context(loaded);
        let defs = loaded.sel.snapshot.definitions(
            &ctx,
            crate::codemode::execute_definition_for(
                &loaded.sel.snapshot,
                full_codemode(&loaded.sel.location.entries),
                flag_enabled_full_and_repl(&loaded.sel.location.entries),
            ),
        );
        let names: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let model = &loaded.resolved;
        let model_ref = model.model_ref();
        let system = crate::prompt::system_parts(
            loaded.sel.agent.system.as_deref(),
            &name_refs,
            &crate::prompt::ModelIdentity::of(&model.model),
            &loaded.initial,
        );
        let key = model
            .language_model
            .route
            .provider_metadata_key
            .clone()
            .unwrap_or_else(|| model.language_model.provider.clone());
        let mut messages =
            crate::lower::to_request_messages(&loaded.messages, &model_ref, Some(&key));
        if step_limit {
            messages.push(LlmMessage::assistant(vec![ContentPart::text(
                MAX_STEPS_PROMPT,
            )]));
        }
        let mut req = LLMRequest::new(model.language_model.clone());
        // A route that already refused an unsigned thinking block requires signatures from now on.
        self.signatures.apply(&mut req);
        req.system = crate::prompt::system_request(system, &loaded.initial, &loaded.rendered);
        req.messages = messages;
        let freeform = model.capabilities().freeform.clone().unwrap_or_default();
        req.tools = defs
            .into_iter()
            .map(|d| ToolEntry::Tool(Box::new(request_tool(d, &freeform))))
            .collect();
        if step_limit {
            req.tool_choice = Some(ToolChoice::parse("none"));
        }
        let estimate = crate::compaction::estimate_prompt(loaded, &self.estimate_tools(loaded));
        let max = crate::prompt::output_limit(
            model.output_limit().max(0) as u64,
            model.context_limit().max(0) as u64,
            Some(estimate),
            crate::prompt::WINDOW_HEADROOM,
        );
        req.generation = Some(GenerationOptions {
            max_tokens: Some(max as f64),
            ..Default::default()
        });
        self.session_http(&loaded.sel.session, &mut req);
        req.cache = request_cache(model);
        (req, names)
    }

    /// The per-session request headers and prompt cache key every model request of a session carries
    /// (`SessionModelRequest.prepare`: primary, compaction, title and generate requests alike).
    pub(crate) fn session_http(&self, s: &SessionInfo, req: &mut LLMRequest) {
        let affinity = s
            .parent_id
            .clone()
            .or_else(|| s.fork.as_ref().map(|f| f.session_id.clone()))
            .unwrap_or_else(|| s.id.clone());
        let mut headers = indexmap::IndexMap::new();
        headers.insert("x-opencode-session-id".into(), s.id.clone());
        if let Some(p) = &s.parent_id {
            headers.insert("x-opencode-parent-session-id".into(), p.clone());
        }
        headers.insert("x-session-affinity".into(), affinity.clone());
        headers.insert("X-Session-Id".into(), affinity.clone());
        if let Some(p) = &s.parent_id {
            headers.insert("x-parent-session-id".into(), p.clone());
        }
        // `App.useragent`: opencode/<channel>/<version>/<app name> (core/src/app.ts).
        headers.insert(
            "User-Agent".into(),
            format!(
                "opencode/{}/{}/{}",
                oc_util::version::CHANNEL,
                self.app.version,
                oc_util::version::ARTIFACT
            ),
        );
        headers.insert("x-opencode-project".into(), s.project_id.clone());
        headers.insert("x-opencode-session".into(), affinity.clone());
        headers.insert(
            "x-opencode-client".into(),
            oc_util::version::ARTIFACT.into(),
        );
        req.http = Some(HttpOptions {
            headers: Some(headers),
            ..Default::default()
        });
        static SESSION_AFFINITY: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| {
                regex::Regex::new(r"^ses_[0-9a-f]{64}$").expect("session affinity regex")
            });
        req.prompt_cache_key = Some(if SESSION_AFFINITY.is_match(&affinity) {
            affinity[4..].to_string()
        } else {
            affinity
        });
    }

    /// Runs the `session.context` (and `session.model.request`) plugin hooks on a primary request.
    pub async fn shape_primary(
        &self,
        loaded: &Loaded,
        req: &mut LLMRequest,
    ) -> anyhow::Result<crate::plugin_request::Shaped> {
        let s = &loaded.sel.session;
        crate::plugin_request::shape(
            &self.app.plugins,
            &loaded.sel.location.key,
            crate::plugin_request::Kind::Primary,
            &s.id,
            &loaded.sel.agent.id,
            &loaded.resolved.model_ref(),
            req,
            None,
            loaded.sel.agent.system.as_deref(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn tool_runner(
        self: &Arc<Self>,
        loaded: &Loaded,
        assistant: &str,
        renamed: Option<HashMap<String, String>>,
    ) -> Arc<dyn ToolRunner> {
        let entries = &loaded.sel.location.entries;
        // The location's web search registry with its config selection (`opencode.config.websearch`).
        if let Some(selection) = crate::plugins::config_websearch_selection(entries)
            && let Some(websearch) = self.app.plugins.websearch_for(&loaded.sel.location.key)
        {
            websearch.set_config_selection(Some(selection));
        }
        let tool_output = oc_config::fold::tool_output(entries);
        let config = ToolConfig {
            tool_output_max_lines: tool_output.and_then(|t| t.max_lines).map(|v| v as usize),
            tool_output_max_bytes: tool_output.and_then(|t| t.max_bytes).map(|v| v as usize),
            subagent_depth: Some(oc_config::fold::subagent_depth(entries)),
            shell: oc_config::fold::shell(entries).map(str::to_string),
            instructions_claude: oc_config::discovery::instructions_claude(),
            codemode_agents: oc_config::flag::enabled(entries, "codemode_agents"),
            codemode_repl: oc_config::flag::enabled(entries, "codemode_repl"),
            image_model: match oc_config::fold::image_generate(entries) {
                Some(oc_config::schema::ImageGenerate::Settings { model: Some(m) }) => {
                    Some(oc_tools::tools::image_generate::ConfiguredModel {
                        provider_id: m.provider_id.clone(),
                        model: m.model.clone(),
                        variant: m.variant.clone(),
                    })
                }
                _ => None,
            },
            video_model: match oc_config::fold::video_generate(entries) {
                Some(oc_config::schema::VideoGenerate::Settings { model: Some(m) }) => {
                    Some(oc_tools::tools::image_generate::ConfiguredModel {
                        provider_id: m.provider_id.clone(),
                        model: m.model.clone(),
                        variant: m.variant.clone(),
                    })
                }
                _ => None,
            },
            ..Default::default()
        };
        // The tools advertised in this request: a call to a known tool that was not offered (e.g. `patch`
        // for models that edit with `edit`/`write`) fails with "Tool is not available for this request"
        // (core/src/tool.ts Snapshot.execute `input.definitions`).
        let ctx = self.definition_context(loaded);
        let advertised: HashMap<String, String> = renamed.unwrap_or_else(|| {
            loaded
                .sel
                .snapshot
                .definitions(
                    &ctx,
                    crate::codemode::execute_definition_for(
                        &loaded.sel.snapshot,
                        full_codemode(&loaded.sel.location.entries),
                        flag_enabled_full_and_repl(&loaded.sel.location.entries),
                    ),
                )
                .into_iter()
                .map(|d| (d.name.clone(), d.name))
                .collect()
        });
        Arc::new(LocalTools {
            key: loaded.sel.location.key.clone(),
            engine: self.clone(),
            advertised,
            snapshot: loaded.sel.snapshot.clone(),
            config: Arc::new(config),
            session: loaded.sel.session.clone(),
            agent: loaded.sel.agent.id.clone(),
            message_id: assistant.into(),
            project: loaded.sel.location.project.clone(),
            mcp: loaded.sel.mcp.clone(),
            mcp_skill_entries: loaded.sel.mcp_skill_entries.clone(),
            full_codemode: full_codemode(entries),
            opencode_api_enabled: oc_config::flag::enabled(
                &loaded.sel.location.entries,
                "opencode_api",
            ),
            skills: Arc::new(
                loaded
                    .sel
                    .skills
                    .iter()
                    .map(|s| oc_tools::host::SkillInfo {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        description: s.description.clone(),
                        path: s.path.clone(),
                        content: s.content.clone(),
                        files: s.files.clone(),
                    })
                    .collect(),
            ),
        })
    }

    /// `drain`: `Effect.fn("SessionRunner.drain", { root: true })`, so each drain is one turn under a trace of its
    /// own, whatever woke it (`oc_util::trace::root`); the work it forks keeps that trace.
    pub async fn drain(
        self: &Arc<Self>,
        session_id: &str,
        force: bool,
        promotable: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        // Boxed: the turn's future is large and is not built on the execution task's stack.
        oc_util::trace::root(Box::pin(
            self.drain_turn(session_id, force, promotable, cancel),
        ))
        .await
    }

    async fn drain_turn(
        self: &Arc<Self>,
        session_id: &str,
        mut force: bool,
        promotable: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        let bus = &self.app.bus;
        let locks = &self.app.sessions.locks;
        let mut continuing = false;
        let mut step: u32 = 1;
        let mut entering = true;
        // Whether a step ran in this drain: only drains that ran the model reach the idle hook.
        let mut stepped = false;
        if !force {
            let Some(pending) = inbox::next_promotable(bus, session_id, Scope::Input)? else {
                return Ok(());
            };
            if promotable == Scope::Steer
                && pending.delivery == oc_schema::event::Delivery::Queue
                && !pending.is_control()
            {
                return Ok(());
            }
        }
        // The execution runs inside the session's Location (`instances.provide(session)`): one whose directory is
        // gone fails before anything is delivered.
        if let Ok(session) = self.app.sessions.get(session_id) {
            self.location(&session.location.directory)
                .await
                .map_err(DrainError::Failed)?;
        }
        settle_stale(bus, session_id)?;
        loop {
            if cancel.is_cancelled() {
                return Err(DrainError::Interrupted);
            }
            // ---- advanceToStep ----
            let ready = loop {
                if let Ok(session) = self.app.sessions.get(session_id)
                    && self
                        .locations
                        .lock()
                        .get(&session.location.directory)
                        .is_some_and(|l| l.is_closed())
                {
                    self.app.model_transport.close(session_id);
                    self.locations.lock().retain(|_, l| !l.is_closed());
                    oc_util::trace::reroot();
                    continue;
                }
                let pending = {
                    let lock = locks.get(session_id);
                    let _g = lock.lock().await;
                    let next = inbox::next_promotable(
                        bus,
                        session_id,
                        if entering || !continuing {
                            Scope::Input
                        } else {
                            Scope::Steer
                        },
                    )?;
                    if let Some(n) = &next {
                        if n.kind == "compaction" {
                            bus.commit(vec![
                                Durable1::from(SessionEvent::InboxDelivered {
                                    session_id: session_id.into(),
                                    inbox_id: n.id.clone(),
                                }),
                                Durable1::from(SessionEvent::CompactionStarted {
                                    session_id: session_id.into(),
                                    reason: oc_schema::message::CompactionReason::Manual,
                                    input_id: Some(n.id.clone()),
                                }),
                            ])?;
                        } else if n.kind == "move" {
                            self.app.model_transport.close(session_id);
                            let p = &n.payload;
                            bus.commit(vec![
                                Durable1::from(SessionEvent::InboxDelivered {
                                    session_id: session_id.into(),
                                    inbox_id: n.id.clone(),
                                }),
                                Durable1::from(SessionEvent::Moved {
                                    session_id: session_id.into(),
                                    location: serde_json::from_value(p["location"].clone())?,
                                    project_id: p["projectID"].as_str().unwrap_or_default().into(),
                                    subpath: p["subpath"].as_str().map(str::to_string),
                                }),
                            ])?;
                        }
                    }
                    next
                };
                if !continuing
                    && pending.as_ref().map(|p| p.delivery)
                        != Some(oc_schema::event::Delivery::Steer)
                {
                    entering = true;
                    step = 1;
                }
                if let Some(p) = &pending {
                    if p.kind == "move" {
                        self.invalidate_locations();
                        // Upstream returns `DrainResult.Moved` and drains again: a new root span.
                        oc_util::trace::reroot();
                        force = false;
                        continue;
                    }
                    if p.kind == "compaction" {
                        let input_id = p.id.clone();
                        let fail = |error: SessionError| {
                            bus.commit_one(SessionEvent::CompactionFailed {
                                session_id: session_id.into(),
                                reason: oc_schema::message::CompactionReason::Manual,
                                error,
                                input_id: Some(input_id.clone()),
                                cost: None,
                                tokens: None,
                            })
                        };
                        let result = async {
                            let sel = self.select(session_id).await?;
                            let loaded = self
                                .load_for(sel, crate::plugin_request::Kind::Compaction)
                                .await?;
                            self.compact(
                                &loaded,
                                crate::compaction::Trigger::Manual {
                                    input_id: input_id.clone(),
                                },
                                cancel.clone(),
                            )
                            .await
                        }
                        .await;
                        match result {
                            Ok(outcome) => {
                                // v2.4.6 llm.ts:174: a completed manual compaction clears learned media caps.
                                if matches!(outcome, crate::compaction::CompactOutcome::Completed) {
                                    crate::media_limit::MEDIA_LIMITS.clear_session(session_id);
                                }
                            }
                            Err(e)
                                if e.downcast_ref::<crate::compaction::Interrupted>().is_some()
                                    || cancel.is_cancelled() =>
                            {
                                fail(SessionError::new("aborted", "Compaction cancelled"))?;
                                return Err(DrainError::Interrupted);
                            }
                            Err(e) => {
                                fail(crate::errors::unknown(&e))?;
                            }
                        }
                        force = false;
                        continue;
                    }
                }
                if !force
                    && !continuing
                    && (pending.is_none()
                        || (pending.as_ref().unwrap().delivery
                            == oc_schema::event::Delivery::Queue
                            && promotable == Scope::Steer))
                {
                    // Control-only drains such as a manual compaction never ran the model, so they skip the hook.
                    if pending.is_some() || !stepped {
                        return Ok(());
                    }
                    // The session would go idle; a plugin may admit input to keep this execution working.
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DrainError::Interrupted),
                        result = Box::pin(self.idle_hook(session_id)) => result.map_err(DrainError::Failed)?,
                    }
                    if !inbox::has(bus, session_id, None)? {
                        return Ok(());
                    }
                    continue;
                }
                let selected = self.prepare_context(session_id).await?;
                let scope = if entering && !continuing {
                    promotable
                } else {
                    Scope::Steer
                };
                let Some(promoted) = inbox::promote(bus, locks, session_id, scope).await? else {
                    continue;
                };
                if promoted > 0
                    && selected.session.parent_id.is_none()
                    && crate::title::is_untitled(&selected.session)
                    && self.spawn_title(session_id)
                {
                    // Upstream's forked title fiber gets its turn at the step's next yield point, before the
                    // step's model context is loaded. A task spawned from a tokio worker waits in that worker's
                    // LIFO slot (not stealable) until this task yields, which can be only once the step's request
                    // is out; yield once so the title starts first.
                    tokio::task::yield_now().await;
                }
                if promoted > 0 {
                    step = 1;
                }
                let loaded = self.load(selected).await?;
                break loaded;
            };
            // Boxed: a step (its compaction, the provider stream, the tools) is the turn's largest future.
            continuing = Box::pin(self.run_step(ready, step, cancel.clone())).await?;
            stepped = true;
            step += 1;
            force = false;
            entering = false;
        }
    }

    /// `hooks.trigger("session", "experimental.idle", {sessionID, background})`: the built-in goal plugin's hook,
    /// then the plugins'. A plugin hook failure fails the execution.
    async fn idle_hook(self: &Arc<Self>, session_id: &str) -> anyhow::Result<()> {
        let session = self.app.sessions.get(session_id)?;
        let key = crate::location::canonical_directory(&session.location.directory);
        let background = self.outstanding(session_id);
        if self.goal_enabled(&session) {
            self.goal_idle(session_id, &background).await;
        }
        if self
            .app
            .plugins
            .has_hook(&key, "session.experimental.idle", None)
        {
            let event = serde_json::json!({ "sessionID": session_id, "background": background });
            self.app
                .plugins
                .trigger(&key, "session.experimental.idle", event)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Ok(())
    }

    /// `FiberMap.run(titles, sessionID, title.generate(sessionID), { onlyIfMissing: true })`; false when one
    /// already runs.
    fn spawn_title(self: &Arc<Self>, session_id: &str) -> bool {
        if !self.titles.lock().insert(session_id.to_string()) {
            return false;
        }
        let this = self.clone();
        let id = session_id.to_string();
        // The forked fiber keeps the drain's trace.
        tokio::spawn(oc_util::trace::inherit(async move {
            if let Err(e) = this.generate_title(&id).await {
                tracing::warn!(sessionID = %id, error = %e, "title generation failed");
            }
            this.titles.lock().remove(&id);
        }));
        true
    }

    /// `runStep`
    async fn run_step(
        self: &Arc<Self>,
        first: Loaded,
        step: u32,
        cancel: CancellationToken,
    ) -> Result<bool, DrainError> {
        let session_id = first.sel.session.id.clone();
        let mut assistant = oc_schema::id::message();
        let mut retry = Policy::default();
        let mut initial = Some(first);
        let mut recover_continuation = true;
        let mut recover_overflow = true;
        let mut recover_signature = true;
        // `MAX_MEDIA_RECOVERIES` (v2.4.6 llm.ts:47).
        let mut media_recoveries: u32 = 4;
        let mut retry_attempt: Option<u32> = None;
        loop {
            let loaded = match initial.take() {
                Some(l) => l,
                None => {
                    let sel = self.prepare_context(&session_id).await?;
                    self.load(sel).await?
                }
            };
            match self
                .compact(&loaded, crate::compaction::Trigger::Auto, cancel.clone())
                .await
            {
                Ok(crate::compaction::CompactOutcome::Failed(e)) => {
                    return Err(DrainError::Failed(crate::errors::StepFailed(e).into()));
                }
                Ok(crate::compaction::CompactOutcome::Completed) => {
                    crate::media_limit::MEDIA_LIMITS.clear_session(&session_id);
                    assistant = oc_schema::id::message();
                    continue;
                }
                Ok(crate::compaction::CompactOutcome::Skipped) => {}
                Err(e) if e.downcast_ref::<crate::compaction::Interrupted>().is_some() => {
                    return Err(DrainError::Interrupted);
                }
                Err(e) => return Err(DrainError::Failed(e)),
            }
            self.precompute(&loaded, false)
                .await
                .map_err(DrainError::Failed)?;
            let step_limit = loaded.sel.agent.steps.is_some_and(|s| step >= s);
            let (mut request, _) = self.request(&loaded, step_limit);
            let empty_signature =
                crate::thinking_signature::ThinkingSignature::sends_empty_signature(&request);
            // The route this attempt asks, kept for a signature refusal (`recoverSignature`).
            let attempt_request = request.clone();
            let shaped = self
                .shape_primary(&loaded, &mut request)
                .await
                .map_err(DrainError::Failed)?;
            // Upstream model-request.ts applies these transformations after the
            // context/model-request hooks, so plugin-generated parts are handled too.
            // Preserve the upstream order: unsupportedParts, then boundImages.
            crate::prompt::unsupported_parts(
                &mut request.messages,
                &loaded.resolved.capabilities().input,
                &loaded.resolved.model.provider_id,
            );
            // v2.4.6 `boundMedia(..., mediaLimits.bounds(session, model))`: default image and audio/video budgets
            // plus what earlier media-limit / payload-too-large rejections taught this (session, route).
            let media_route = {
                let model = loaded.resolved.model_ref();
                crate::media_limit::route_key(
                    &model.provider_id,
                    &model.id,
                    &attempt_request.base_url(),
                )
            };
            crate::media_limit::bound_media(
                &mut request.messages,
                crate::media_limit::MEDIA_LIMITS
                    .bounds(&session_id, &media_route)
                    .as_ref(),
            );
            let sent_media = crate::media_limit::measure_media(&request.messages);
            let key = loaded.sel.location.key.clone();
            // `webSocket: "session"` + `model.transport === "websocket"` (model-request.ts): the session's socket
            // carries the step when the route offers one; HTTP hooks still wrap any HTTP fallback.
            let web_socket =
                (loaded.resolved.transport.as_deref() == Some("websocket")).then(|| {
                    let interceptor = crate::plugin_request::ws_hooks(
                        &self.app.plugins,
                        &key,
                        crate::plugin_request::Kind::Primary,
                        &session_id,
                        &loaded.sel.agent.id,
                        &loaded.resolved.model_ref(),
                    );
                    let idle = crate::model_transport::IdleTimeout::from_chunk_timeout(
                        loaded.resolved.chunk_timeout,
                    );
                    self.app
                        .model_transport
                        .bind(&session_id, interceptor, idle)
                });
            let retry_hook: Option<step::RetryHook> = crate::plugin_request::has_retry_hook(
                &self.app.plugins,
                &key,
                &loaded.resolved.model.provider_id,
            )
            .then(|| {
                let plugins = self.app.plugins.clone();
                let (session, agent, model) = (
                    session_id.clone(),
                    loaded.sel.agent.id.clone(),
                    loaded.resolved.model_ref(),
                );
                let hook: step::RetryHook = Arc::new(move |error, attempt, decision| {
                    let (plugins, key, session, agent, model) = (
                        plugins.clone(),
                        key.clone(),
                        session.clone(),
                        agent.clone(),
                        model.clone(),
                    );
                    Box::pin(async move {
                        crate::plugin_request::retry(
                            &plugins, &key, &session, &agent, &model, &error, attempt, decision,
                        )
                        .await
                    })
                });
                hook
            });
            let cost: Vec<crate::usage::Cost> = loaded
                .resolved
                .cost()
                .iter()
                .map(|c| crate::usage::Cost {
                    tier_size: c.tier.as_ref().map(|t| t.size.max(0) as u64),
                    input: c.input,
                    output: c.output,
                    cache_read: c.cache.read,
                    cache_write: c.cache.write,
                })
                .collect();
            let resolved = &loaded.resolved;
            let key = resolved
                .language_model
                .route
                .provider_metadata_key
                .clone()
                .unwrap_or_else(|| resolved.language_model.provider.clone());
            let outcome = step::attempt(step::Input {
                bus: self.app.bus.clone(),
                client: self.client.clone(),
                session_id: session_id.clone(),
                assistant_message_id: assistant.clone(),
                agent: loaded.sel.agent.id.clone(),
                model: resolved.model_ref(),
                provider_metadata_key: key,
                cost,
                request,
                tool_choice_none: step_limit,
                tools: self.tool_runner(&loaded, &assistant, shaped.tools),
                retry_hook,
                http_hook: shaped.http,
                web_socket,
                snapshots: self.snapshotter(&loaded),
                recover_continuation,
                retry: &mut retry,
                cancel: cancel.clone(),
                location_closed: {
                    let location = loaded.sel.location.clone();
                    Arc::new(move || location.is_closed())
                },
                interruption: {
                    let app = self.app.clone();
                    let key = session_id.clone();
                    Some(Arc::new(move || {
                        app.coordinator.get().and_then(|c| c.interruption(&key))
                    }))
                },
                handoff_prepared: {
                    let shell = self.shell.clone();
                    Some(Arc::new(move || shell.handoff_prepared()))
                },
                retry_attempt,
                recover_overflow: {
                    let this = self.clone();
                    let loaded_ref = &loaded;
                    let cancel = cancel.clone();
                    let enabled = recover_overflow;
                    Box::new(move || {
                        Box::pin(async move {
                            enabled
                                && matches!(
                                    this.compact(
                                        loaded_ref,
                                        crate::compaction::Trigger::Overflow,
                                        cancel
                                    )
                                    .await,
                                    Ok(crate::compaction::CompactOutcome::Completed)
                                )
                        })
                    })
                },
                sends_empty_signature: empty_signature,
                recover_media: {
                    let enabled = media_recoveries > 0;
                    let session = session_id.clone();
                    let route = media_route;
                    let (counts, bytes) = sent_media;
                    Some(Box::new(move |failure: oc_ai::AIError| {
                        Box::pin(async move {
                            if !enabled {
                                return false;
                            }
                            let limits = &crate::media_limit::MEDIA_LIMITS;
                            if failure.classification()
                                == Some(oc_ai::error::FailureClassification::MediaLimit)
                            {
                                let detail =
                                    [Some(failure.message.as_str()), failure.body.as_deref()]
                                        .into_iter()
                                        .flatten()
                                        .filter(|v| !v.is_empty())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                return limits
                                    .record_count_failure(&session, &route, &detail, counts);
                            }
                            limits.record_payload_failure(&session, &route, bytes)
                        })
                    }))
                },
                recover_signature: {
                    let signatures = self.signatures.clone();
                    let enabled = recover_signature;
                    let failed = attempt_request;
                    Box::new(move || {
                        Box::pin(async move {
                            if !enabled {
                                return false;
                            }
                            signatures.reject(&failed);
                            true
                        })
                    })
                },
            })
            .await;
            match outcome {
                Ok(Outcome::Completed { needs_continuation }) => {
                    // The session is about to go idle, which leaves the background summary time to finish.
                    if !needs_continuation {
                        self.precompute(&loaded, true)
                            .await
                            .map_err(DrainError::Failed)?;
                    }
                    return Ok(needs_continuation);
                }
                Ok(Outcome::Retry {
                    error,
                    decision,
                    fresh_assistant,
                }) => {
                    crate::retry::wait(
                        &self.app.bus,
                        &session_id,
                        &assistant,
                        decision,
                        error,
                        &cancel,
                    )
                    .await?;
                    // A failure after output started keeps that message; the retry streams into a new one and history
                    // replays the failed one cut at its last local call that ran (no continuation prompt since 2.3.0).
                    if fresh_assistant {
                        assistant = oc_schema::id::message();
                    }
                    retry_attempt = Some(decision.attempt);
                }
                Ok(Outcome::OutputLimit { needs_continuation }) => {
                    // The current response is included. User input or any other finish breaks the streak.
                    if self
                        .output_limit_exhausted(&session_id)
                        .map_err(DrainError::Failed)?
                    {
                        return Err(DrainError::Failed(
                            crate::errors::StepFailed(SessionError::new(
                                "output-limit",
                                "Response still truncated after two output token limit continuations",
                            ))
                            .into(),
                        ));
                    }
                    if needs_continuation {
                        return Ok(true);
                    }
                    self.app.bus.commit_one(SessionEvent::Synthetic {
                        session_id: session_id.clone(),
                        text: CONTINUE_AFTER_OUTPUT_LIMIT.into(),
                        description: None,
                        metadata: None,
                    })?;
                    assistant = oc_schema::id::message();
                    retry_attempt = None;
                }
                Ok(Outcome::Compacted) => {
                    recover_overflow = false;
                    crate::media_limit::MEDIA_LIMITS.clear_session(&session_id);
                    assistant = oc_schema::id::message();
                    retry_attempt = None;
                }
                Ok(Outcome::TrimMedia) => {
                    media_recoveries = media_recoveries.saturating_sub(1);
                    retry_attempt = None;
                }
                Ok(Outcome::RecoverFull) => {
                    recover_continuation = false;
                    retry_attempt = None;
                }
                Ok(Outcome::RequireSignature) => {
                    // The route now requires signatures, so the next attempt drops the unsigned thinking it refused.
                    recover_signature = false;
                    retry_attempt = None;
                }
                Err(StepError::Interrupted) => return Err(DrainError::Interrupted),
                Err(StepError::Declined) => {
                    // Upstream records `stopReason("user")` when a decline ends
                    // the drain, so settlement is a user interruption (idle
                    // append), not a shutdown.
                    self.app
                        .coordinator()
                        .record_stop_reason(&session_id, crate::coordinator::Reason::User);
                    return Err(DrainError::Interrupted);
                }
                Err(StepError::Failed(f)) => return Err(DrainError::Failed(f.into())),
                Err(StepError::Defect(e)) => return Err(DrainError::Failed(e)),
            }
            if cancel.is_cancelled() {
                return Err(DrainError::Interrupted);
            }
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
}

/// `SessionHistory.entriesForRunner`: messages from the latest completed compaction that `model` can replay.
mod check;

pub use check::CheckEnv;
use check::{ExecutionDriver, GitSnapshots, LocalTools, RunnerTools};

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
mod freeform_tests {
    use super::*;
    use oc_schema::{Freeform, FreeformFormat};
    use serde_json::{Value, json};

    /// session-model-request-hooks.test.ts "advertises only supported freeform formats without removing tools or
    /// changing the shared definitions" (2.3.0).
    #[test]
    fn advertises_only_supported_freeform_formats() {
        let input_schema = json!({ "type": "object", "properties": { "value": { "type": "string" } }, "required": ["value"] });
        let formats = [
            Freeform::Text { field: None },
            Freeform::Regex {
                pattern: "[0-9]+".into(),
                field: None,
            },
            Freeform::Lark {
                grammar: "start: \"x\"".into(),
                field: None,
            },
        ];
        let definitions: Vec<oc_tools::ToolDefinition> = formats
            .iter()
            .map(|f| {
                oc_tools::ToolDefinition::new(f.format().as_str(), "", input_schema.clone())
                    .with_freeform(Some(f.clone()))
            })
            .collect();
        let cases: [&[FreeformFormat]; 4] = [
            &[],
            &[],
            &[FreeformFormat::Text, FreeformFormat::Lark],
            &[FreeformFormat::Regex],
        ];
        for supported in cases {
            let tools: Vec<(String, Value, Option<Freeform>)> = definitions
                .iter()
                .cloned()
                .map(|d| request_tool(d, supported))
                .map(|t| (t.name, Value::Object(t.input_schema), t.freeform))
                .collect();
            let expected: Vec<(String, Value, Option<Freeform>)> = formats
                .iter()
                .map(|f| {
                    (
                        f.format().as_str().to_string(),
                        input_schema.clone(),
                        supported.contains(&f.format()).then(|| f.clone()),
                    )
                })
                .collect();
            assert_eq!(tools, expected);
        }
        // The shared definitions keep their encoding.
        assert!(definitions.iter().all(|d| d.freeform.is_some()));
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use crate::app::App;

    /// v2.4.6: `opencode.session.interrupt` is exposed without requiring the experimental
    /// full-Code-Mode bundle (`full_codemode` off by default in a release channel).
    #[tokio::test]
    async fn session_interrupt_is_registered_without_full_codemode() {
        let tmp = tempfile::tempdir().unwrap();
        let mut global = oc_util::Global::resolve();
        for dir in ["data", "config", "cache", "state", "bin", "tmp", "work"] {
            let path = tmp.path().join(dir);
            std::fs::create_dir_all(&path).unwrap();
            match dir {
                "data" => global.data = path,
                "config" => global.config = path,
                "cache" => global.cache = path,
                "state" => global.state = path,
                "bin" => global.bin = path,
                "tmp" => global.tmp = path,
                _ => {}
            }
        }
        let work = tmp.path().join("work");
        let db =
            oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
        let app = App::new(global, db, "2.4.6");
        let engine = Engine::new(app.clone(), &crate::services::default_services(&app));
        engine.install();
        let location = engine
            .location(&work.to_string_lossy())
            .await
            .expect("location loads");
        assert!(
            !oc_config::flag::enabled(&location.entries, "full_codemode"),
            "fixture runs a release-channel default config"
        );
        let mcp = engine.mcp(&location).await;
        let registry = engine.base_registry(&location, &mcp).await;
        assert!(
            registry
                .list()
                .iter()
                .any(|(_, tool)| tool.name() == "interrupt"),
            "opencode.session.interrupt is registered without full_codemode: {:?}",
            registry
                .list()
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        );
    }
}
