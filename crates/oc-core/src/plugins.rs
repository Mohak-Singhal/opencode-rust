//! Server plugins (`core/src/plugin.ts`, `core/src/plugin/{supervisor,host,hooks}.ts`) over the
//! oc-plugin Bun sidecar.
//!
//! One [`Plugins`] per server process (owned by [`crate::app::App`]). The [`PluginHost`] is created
//! the first time a location configures plugin operations; the Bun sidecar itself only starts when
//! an operation needs a package or local plugin. With no plugins configured nothing here does any
//! work: hooks and transforms return their input unchanged.
//!
//! Locations are named by the directory string they were requested with (the location cache key,
//! [`Location::key`]), like upstream's `Location.Ref`.
//!
//! Domain transforms run between the native transforms that upstream registers before the plugins
//! (`pre` internal plugins) and the ones after them (`post`); see the `*_with_plugins` helpers. A
//! transform result is cached per (location, domain) until the plugin registrations change
//! (`domain_revision`) or the native input changes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use futures::future::BoxFuture;
use oc_plugin::{
    ApiError, HookError, HostEvent, HostOptions, InternalPlugins, LoadRequest, LoadResult,
    LocationRef, Operation, PluginApi, PluginHost,
};
use oc_tools::{Registry, Tool, ToolContext};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use crate::bus::Bus;
use crate::location::Location;

/// Built-in (internal) plugin ids in activation order (`core/src/plugin/internal.ts` `pre`, the
/// provider and web-search plugins, `post`), as `plugin.list` reports them.
pub const BUILTIN_PLUGINS: [&str; 105] = [
    "opencode.tool.input.repair",
    "opencode.config.worktree",
    "opencode.config.mcp",
    "opencode.mcp.codemode.defaults",
    "opencode.wellknown",
    "opencode.vcs.git",
    "opencode.agent",
    "opencode.fork-notice",
    "opencode.home-memory",
    "opencode.plan",
    "opencode.command",
    "opencode.goal",
    "opencode.skill",
    "opencode.vcs.hg",
    "opencode.models.dev",
    "opencode.provider.amazon.bedrock",
    "opencode.provider.azure",
    "opencode.provider.cerebras",
    "opencode.provider.chatgpt",
    "opencode.provider.cloudflare.ai.gateway",
    "opencode.provider.cloudflare.workers.ai",
    "opencode.provider.databricks",
    "opencode.provider.digitalocean",
    "opencode.provider.github.copilot",
    "opencode.provider.gitlab",
    "opencode.provider.google-ai-plan",
    "opencode.provider.google.vertex",
    "opencode.provider.kilo",
    "opencode.provider.llmgateway",
    "opencode.provider.lmstudio",
    "opencode.provider.modal",
    "opencode.provider.neon",
    "opencode.provider.nvidia",
    "opencode.provider.ollama",
    "opencode.provider.opencode",
    "opencode.provider.snowflake.cortex",
    "opencode.provider.openai",
    "opencode.provider.openai-context-caps",
    "opencode.provider.openrouter",
    "opencode.provider.poe",
    "opencode.provider.prompt-cache-key",
    "opencode.provider.sap.ai.core",
    "opencode.provider.vllm",
    "opencode.provider.xai",
    "opencode.provider.zenmux",
    "opencode.provider.claude-agent",
    "opencode.websearch.exa",
    "opencode.websearch.firecrawl",
    "opencode.websearch.parallel",
    "opencode.websearch.tavily",
    "opencode.websearch.tinyfish",
    "opencode.tool.patch",
    "opencode.prompt.openai",
    "opencode.prompt.anthropic",
    "opencode.prompt.arcee",
    "opencode.prompt.meta",
    "opencode.prompt.verbosity",
    "opencode.prompt.identity",
    "opencode.tool.edit",
    "opencode.tool.glob",
    "opencode.tool.grep",
    "opencode.tool.image-generate",
    "opencode.tool.video-generate",
    "opencode.tool.classify",
    "opencode.tools",
    "opencode.tools.mcp-events",
    "opencode.tools.mcp-resources",
    "opencode.tool.question",
    "opencode.tool.read",
    "opencode.tool.artifact",
    // 2.3.1: replaces `opencode.tool.schedule`; its tools and `/automation` need automations enabled (top-level `automations`, 2.4.1).
    "opencode.tool.automation",
    "opencode.tool.cancel",
    "opencode.tool.cd",
    "opencode.tool.machine",
    "opencode.tool.session-interrupt",
    "opencode.tool.session-search",
    "opencode.tool.shell",
    "opencode.tool.skill",
    "opencode.tool.subagent",
    "opencode.tool.codemode-agents",
    "opencode.tool.todo",
    "opencode.tool.webfetch",
    "opencode.tool.websearch",
    "opencode.tool.write",
    "opencode.warming",
    "opencode.config.instruction",
    "opencode.config.reference",
    "opencode.config.agent",
    "opencode.browser",
    "opencode.config.command",
    "opencode.config.compaction",
    "opencode.config.formatter",
    "opencode.config.image",
    "opencode.config.location-watcher",
    "opencode.config.shell",
    "opencode.config.session-search",
    "opencode.config.snapshot",
    "opencode.config.tool-output",
    "opencode.config.compatibility",
    "opencode.config.skill",
    "opencode.mcp.skill",
    "opencode.config.provider",
    // Runs the dynamic npm SDK loader after SDK, instance and external plugins registered their `sdk` hooks (#60380).
    "opencode.provider.dynamic",
    "opencode.config.websearch",
    "opencode.config.policy",
];

/// Index of the first `post` internal plugin in [`BUILTIN_PLUGINS`].
const POST_START: usize = 85;

mod activation;
mod adapters;
mod api;
mod catalog;
mod contributions;
mod domains;
mod execution;
mod hooks;
mod hosts;

pub use adapters::{
    EditedTool, PluginTool, config_websearch_selection, declined_tool_error, with_cause,
};
use adapters::{
    PluginOAuth, PluginSearch, PluginStrategy, PluginVcs, RenamedSearch, native_tool_error,
    native_vcs, native_worktree,
};
pub use api::CoreApi;
use catalog::{
    CatalogValue, HashWriter, record_from_json, record_json, result_json, same_definition,
    skill_files_from_json, skill_files_json, skill_from_json,
};
pub use catalog::{skill_json, tool_json, tool_value};

/// The opencode-rs-native internal plugins in upstream order.
pub fn internal_plugins() -> InternalPlugins {
    InternalPlugins {
        pre: BUILTIN_PLUGINS[..POST_START]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        post: BUILTIN_PLUGINS[POST_START..]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    }
}

/// `Plugin.Info` of a built-in plugin.
pub fn builtin_info(id: &str) -> Value {
    json!({ "id": id, "source": { "type": "builtin" }, "features": { "server": true }, "state": { "status": "active" } })
}

/// The domains a restart notifies, in order: `policy` and `provider` say whether `opencode.config.policy` and
/// `opencode.config.provider` restarted (both transform providers).
fn activation_notifications(policy: bool, provider: bool) -> impl Iterator<Item = &'static str> {
    let order = if policy {
        ACTIVATION_NOTIFICATIONS
    } else {
        ACTIVATION_NOTIFICATIONS_WITHOUT_POLICY
    };
    order
        .into_iter()
        .filter(move |domain| policy || provider || !matches!(*domain, "provider" | "model"))
}

/// Domains whose `*.updated` notify runs through `State.changes` (#56267): it fires only when the
/// domain's public projection changed since the last notification. Provider and model notify always.
pub const GATED_DOMAINS: [&str; 8] = [
    "integration",
    "agent",
    "command",
    "skill",
    "websearch",
    "reference",
    "plugin",
    "artifact",
];

/// The notifications of a plugin (re)activation after the first, in the order upstream's registry batch
/// publishes them (gated domains only when their projection changed), before `plugin.updated`. A batch notifies
/// each State in the order it first changed, and the restart first closes the restarted plugins' scopes, last
/// plugin first: `opencode.config.policy` (the last one) drops its registrations in reverse, so skill, then web
/// search (2.2.5 added that transform), then provider. Recorded from the 2.2.5 binary.
const ACTIVATION_NOTIFICATIONS: [&str; 8] = [
    "skill",
    "websearch",
    "provider",
    "model",
    "integration",
    "command",
    "agent",
    "reference",
];

/// [`ACTIVATION_NOTIFICATIONS`] when the restart leaves `opencode.config.policy` alone (it is disabled or did not
/// restart): no web search registration closes before the providers' (the 2.2.2 order).
const ACTIVATION_NOTIFICATIONS_WITHOUT_POLICY: [&str; 8] = [
    "skill",
    "provider",
    "model",
    "websearch",
    "integration",
    "command",
    "agent",
    "reference",
];

/// How long a configuration reload's activation waits for the reload's notifications (a safety net for a lost
/// `config.updated`).
const RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Computes a domain's public projection at a location (serialized JSON), for [`Plugins::domain_changed`].
pub type Projector =
    Arc<dyn Fn(String, &'static str) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// `<domain>.updated` event published when a domain changes (the domain State's `notify`).
pub fn domain_event(domain: &str) -> Option<&'static str> {
    Some(match domain {
        "agent" => "agent.updated",
        "command" => "command.updated",
        "skill" => "skill.updated",
        "model" => "model.updated",
        "provider" => "provider.updated",
        "integration" => "integration.updated",
        "websearch" => "websearch.updated",
        "reference" => "reference.updated",
        "artifact" => "artifact.updated",
        _ => return None,
    })
}

/// Turns a configured operation into the sidecar's [`Operation`].
pub fn operations(location: &Location) -> Vec<Operation> {
    match oc_config::sources::plugin_operations(&location.entries, &location.directory) {
        Ok(ops) => ops
            .into_iter()
            .map(|op| match op {
                oc_config::sources::PluginOperation::Add { target, options } => Operation::Add {
                    target,
                    options,
                    mtime: None,
                },
                oc_config::sources::PluginOperation::Remove { target } => {
                    Operation::Remove { target }
                }
            })
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "invalid plugin configuration");
            vec![]
        }
    }
}

/// Inserts a built-in plugin's tools where the plugin registers them: after the tools of the built-in plugins
/// before it, before those after it (`internal.ts` order).
pub fn insert_tools(
    registry: &mut oc_tools::Registry,
    plugin: &str,
    tools: Vec<std::sync::Arc<dyn Tool>>,
) {
    let rank = |id: &str| BUILTIN_PLUGINS.iter().position(|p| *p == id);
    let own = rank(plugin).unwrap_or(usize::MAX);
    let position = registry
        .list()
        .iter()
        .position(|(_, tool)| {
            tool_plugin(tool.as_ref())
                .and_then(rank)
                .is_none_or(|r| r > own)
        })
        .unwrap_or(registry.list().len());
    for (offset, tool) in tools.into_iter().enumerate() {
        let _ = registry.insert(position + offset, tool);
    }
}

/// The built-in plugin that registers a native tool (by registered, un-namespaced name).
pub fn tool_plugin(tool: &dyn Tool) -> Option<&'static str> {
    Some(match tool.name() {
        "patch" => "opencode.tool.patch",
        "edit" => "opencode.tool.edit",
        "glob" => "opencode.tool.glob",
        "grep" => "opencode.tool.grep",
        oc_tools::tools::image_generate::NAME => "opencode.tool.image-generate",
        oc_tools::tools::video_generate::NAME => "opencode.tool.video-generate",
        "list_mcp_resources" | "read_mcp_resource" => "opencode.tools.mcp-resources",
        "question" => "opencode.tool.question",
        "search" | "read" if tool.options().namespace.as_deref() == Some("opencode.session") => {
            "opencode.tool.session-search"
        }
        "read" => "opencode.tool.read",
        "interrupt" if tool.options().namespace.as_deref() == Some("opencode.session") => {
            "opencode.tool.session-interrupt"
        }
        "shell" => "opencode.tool.shell",
        "skill" => "opencode.tool.skill",
        "subagent" => "opencode.tool.subagent",
        "todowrite" => "opencode.tool.todo",
        oc_tools::tools::cd::NAME => "opencode.tool.cd",
        "webfetch" => "opencode.tool.webfetch",
        "websearch" => "opencode.tool.websearch",
        "classify" => "opencode.tool.classify",
        "write" => "opencode.tool.write",
        _ if tool.options().namespace.as_deref() == Some(crate::automation::tools::NAMESPACE) => {
            crate::automation::PLUGIN_ID
        }
        name if crate::artifact::tools::is_artifact_tool(name) => crate::artifact::tools::PLUGIN_ID,
        name if tool.options().namespace.as_deref() == Some("opencode")
            && crate::mcp_events::is_watch_tool(name) =>
        {
            crate::mcp_events::PLUGIN_ID
        }
        _ if crate::console_watches::is_watch_tool(tool) => crate::console_config::PLUGIN_ID,
        _ if matches!(
            tool.options().namespace.as_deref(),
            Some("opencode" | "opencode.session")
        ) =>
        {
            "opencode.tools"
        }
        _ => return None,
    })
}

/// Native function handle of a tool executor.
pub fn tool_handle(id: &str) -> String {
    format!("rs:tool.{id}")
}

/// Native function handle of a command.
pub fn command_handle(name: &str) -> String {
    format!("rs:command.{name}")
}

fn hash_value(value: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.to_string().hash(&mut hasher);
    hasher.finish()
}

#[derive(Default)]
struct LocState {
    /// Latest location, the one `fingerprint` belongs to (watch → reload mapping, replays).
    location: Option<Arc<Location>>,
    /// Operations of the latest requested configuration.
    fingerprint: Option<String>,
    /// Operations the last activation handed to the host (`result` belongs to them).
    loaded: Option<String>,
    /// Local plugin targets (directories) of the last load.
    locals: Vec<PathBuf>,
    result: Option<LoadResult>,
    /// Activations requested/settled (counts; settled when equal).
    progress: Option<watch::Sender<(u64, u64)>>,
    /// Serializes the location's activations, like the supervisor's single consumer.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Starts the activation a configuration reload requested, once the reload notified (see
    /// [`Plugins::ensure_reload`]).
    release: Option<tokio::sync::oneshot::Sender<()>>,
    /// The configured plugins the report skill lists, captured when `opencode.skill` last (re)started.
    report_plugins: Option<Vec<String>>,
    /// Inventory last announced with `plugin.updated` (`None` until the first activation settled).
    announced: Option<Vec<Value>>,
}

impl LocState {
    fn progress(&mut self) -> &watch::Sender<(u64, u64)> {
        self.progress
            .get_or_insert_with(|| watch::channel((0, 0)).0)
    }

    /// Requests an activation: [`Plugins::await_activation`] waits until it settles. Returns the
    /// location's progress channel and gate for [`Plugins::activate`].
    fn request(&mut self) -> PendingActivation {
        let progress = self.progress().clone();
        progress.send_modify(|(requested, _)| *requested += 1);
        PendingActivation {
            progress,
            gate: self.gate.clone(),
            settled: false,
        }
    }

    /// Whether an activation is requested but not settled yet.
    fn pending(&self) -> bool {
        self.progress.as_ref().is_some_and(|p| {
            let (requested, settled) = *p.borrow();
            settled < requested
        })
    }
}

/// A requested activation of a location's plugins; settled once (at the latest when dropped, so an
/// aborted activation cannot leave [`Plugins::await_activation`] waiting).
struct PendingActivation {
    progress: watch::Sender<(u64, u64)>,
    gate: Arc<tokio::sync::Mutex<()>>,
    settled: bool,
}

impl PendingActivation {
    /// The activation is done (ran, skipped or superseded).
    fn settle(&mut self) {
        if !std::mem::replace(&mut self.settled, true) {
            self.progress.send_modify(|(_, settled)| *settled += 1);
        }
    }
}

impl Drop for PendingActivation {
    fn drop(&mut self) {
        self.settle();
    }
}

/// A native function the core exposes to plugins through `{"$fn": "rs:..."}` handles.
pub type NativeFn =
    Arc<dyn Fn(Vec<Value>) -> BoxFuture<'static, Result<Value, ApiError>> + Send + Sync>;

/// Supplies the current tool domain value of a location (`tool.list`).
pub trait ToolSource: Send + Sync {
    fn tool_value(&self, key: String) -> BoxFuture<'static, Option<Value>>;
}

/// Domain change notifications for consumers of plugin-shaped state (e.g. MCP reconciliation).
#[derive(Debug, Clone)]
pub struct DomainChange {
    pub key: String,
    pub domain: String,
}

/// Decoded catalog results keyed by (location key, domain).
type CatalogResultCache = HashMap<(String, String), (u64, u64, Value)>;
/// Decoded catalog transform results keyed by (location key, domain): (revision, input hash, value).
type CatalogTransformCache = HashMap<(String, String), (u64, u64, CatalogValue)>;

/// Phase 8L measurement prototype (E2, env-gated no-retain): when
/// `OPENCODE_E2_EVICT_CATALOG_CACHE=1`, the `provider`/`model` catalog transforms skip
/// retaining their decoded result in `catalog_cache`, so RAM measurement can attribute
/// what that cache holds. Unset, `0`, or any other value is production behaviour
/// unchanged. Revert with the prototype.
fn evict_catalog_cache() -> bool {
    evict_catalog_cache_enabled(std::env::var_os("OPENCODE_E2_EVICT_CATALOG_CACHE").as_deref())
}

/// Pure predicate behind [`evict_catalog_cache`]: enabled iff the value is exactly `"1"`.
/// Factored out so the gate is unit-testable without mutating the process environment.
fn evict_catalog_cache_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

pub struct Plugins {
    global: Arc<oc_util::Global>,
    db: oc_storage::Database,
    bus: Bus,
    app_info: Value,
    /// The built-in GitHub Copilot plugin's runtime state and hooks.
    pub copilot: Arc<crate::copilot::Copilot>,
    /// The built-in OpenAI provider plugins' loaded sign-in state.
    pub openai: Arc<crate::openai::OpenAi>,
    /// The built-in Azure provider plugin's Entra ID token hooks.
    pub azure: Arc<crate::azure::Azure>,
    /// The built-in browser plugin's desktop attachments (`opencode.browser`).
    pub browsers: Arc<crate::browser::Browsers>,
    /// The built-in session warming plugin (`opencode.warming`).
    pub warming: Arc<crate::warming::Warming>,
    /// The built-in Claude Agent provider plugin (`opencode.provider.claude-agent`).
    pub claude: Arc<crate::claude_agent::ClaudeAgent>,
    /// The built-in LM Studio, Ollama and vLLM discovery plugins.
    pub local: Arc<crate::local_providers::LocalProviders>,
    /// Each location's latest model catalog, for built-in hooks that look up the request's model
    /// (`Model.Service.get` in upstream's plugins).
    catalogs: Mutex<HashMap<String, oc_ai::catalog::Catalog>>,
    api: RwLock<Option<Arc<dyn PluginApi>>>,
    host: OnceLock<PluginHost>,
    locations: Mutex<HashMap<String, LocState>>,
    cache: Mutex<CatalogResultCache>,
    /// Native functions by location key and handle.
    natives: Mutex<HashMap<String, HashMap<String, NativeFn>>>,
    /// In-flight tool calls (call id → context) for native executors invoked by plugins.
    inflight: Mutex<HashMap<String, ToolContext>>,
    tool_source: RwLock<Option<Arc<dyn ToolSource>>>,
    changes: broadcast::Sender<DomainChange>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    /// The location-less web search service with the built-in providers (the template every
    /// location's registry starts from).
    websearch: RwLock<Option<Arc<oc_tools::websearch::WebSearch>>>,
    /// Each location's web search registry (built-ins → plugin `websearch` transforms).
    websearch_by_key: Mutex<HashMap<String, Arc<oc_tools::websearch::WebSearch>>>,
    /// Decoded catalog transform results per (location, domain): (revision, input hash, value).
    catalog_cache: Mutex<CatalogTransformCache>,
    watched: Mutex<HashSet<PathBuf>>,
    /// Bumped whenever cached plugin `provider`/`model`/`integration` results are dropped (a
    /// reload, new registrations, a (re)activation): part of [`Plugins::catalog_state`].
    catalog_epoch: std::sync::atomic::AtomicU64,
    /// Projections of the gated domains (`State.changes`) per (location key, domain), as last notified.
    /// They outlive a location rebuild, as upstream reloads its States in place.
    published: Mutex<HashMap<(String, &'static str), String>>,
    projector: RwLock<Option<Projector>>,
    /// Each location's queue of notifications (see [`Plugins::notice`]).
    notices: Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<Notice>>>,
    /// Set by a server that announces configuration reloads itself: their activations wait for it.
    defer_reloads: std::sync::atomic::AtomicBool,
    /// Integrations each location's plugin transforms added in the last catalog build.
    plugin_integrations: Mutex<HashMap<String, HashSet<String>>>,
    /// The policy plugin's watch of the account behind each integration (started with the first location).
    me: Weak<Plugins>,
}

/// A location notification published in order with the location's others.
enum Notice {
    /// `<domain>.updated` unless the domain's projection is unchanged.
    Domain {
        domain: String,
        kind: &'static str,
        at: Option<oc_schema::types::LocationRef>,
    },
    /// `plugin.updated`.
    Inventory {
        at: Option<oc_schema::types::LocationRef>,
    },
    /// Answers once every notification queued before it was published.
    Flushed(tokio::sync::oneshot::Sender<()>),
}

impl Plugins {
    pub fn new(
        global: Arc<oc_util::Global>,
        db: oc_storage::Database,
        bus: Bus,
        version: &str,
    ) -> Arc<Plugins> {
        let (changes, _) = broadcast::channel(256);
        Arc::new_cyclic(|me| Plugins {
            global,
            claude: crate::claude_agent::ClaudeAgent::new(db.clone(), bus.clone(), me.clone()),
            local: crate::local_providers::LocalProviders::new(bus.clone(), me.clone()),
            db,
            copilot: crate::copilot::Copilot::new(bus.clone(), version),
            openai: Arc::new(crate::openai::OpenAi::new()),
            azure: Arc::default(),
            browsers: crate::browser::Browsers::new(bus.clone(), version),
            warming: crate::warming::Warming::new(),
            catalogs: Mutex::new(HashMap::new()),
            bus,
            // `App.Info` of the server (`App.configured(options.app)`: the CLI names itself "cli").
            app_info: json!({ "name": oc_util::version::ARTIFACT, "version": version, "channel": oc_util::version::CHANNEL }),
            api: RwLock::new(None),
            host: OnceLock::new(),
            locations: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            natives: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            tool_source: RwLock::new(None),
            changes,
            watcher: Mutex::new(None),
            websearch: RwLock::new(None),
            websearch_by_key: Mutex::new(HashMap::new()),
            catalog_cache: Mutex::new(HashMap::new()),
            watched: Mutex::new(HashSet::new()),
            catalog_epoch: std::sync::atomic::AtomicU64::new(0),
            published: Mutex::new(HashMap::new()),
            projector: RwLock::new(None),
            notices: Mutex::new(HashMap::new()),
            defer_reloads: std::sync::atomic::AtomicBool::new(false),
            plugin_integrations: Mutex::new(HashMap::new()),
            me: me.clone(),
        })
    }

    /// Installs the function computing domain projections (the backend's list endpoints).
    pub fn set_projector(&self, projector: Projector) {
        *self.projector.write() = Some(projector);
    }

    /// Installs the [`PluginApi`] plugins call back into (the backend's, which serves the
    /// HTTP-equivalent methods). Must happen before the first plugin loads; without it the core's
    /// own [`CoreApi`] answers (storage, events, reloads).
    pub fn set_api(&self, api: Arc<dyn PluginApi>) {
        *self.api.write() = Some(api);
    }

    pub fn set_tool_source(&self, source: Arc<dyn ToolSource>) {
        *self.tool_source.write() = Some(source);
    }

    /// The built-in web search service locations fork their registries from (the first one wins).
    pub fn add_websearch(&self, websearch: Arc<oc_tools::websearch::WebSearch>) {
        let mut base = self.websearch.write();
        if base.is_none() {
            *base = Some(websearch);
        }
    }

    /// Location `key`'s web search service (upstream `WebSearch` is a location node): the
    /// built-in providers plus the providers the location's plugins registered. `None` before a
    /// base service was installed.
    pub fn websearch_for(&self, key: &str) -> Option<Arc<oc_tools::websearch::WebSearch>> {
        let base = self.websearch.read().clone()?;
        Some(
            self.websearch_by_key
                .lock()
                .entry(key.to_string())
                .or_insert_with(|| {
                    let websearch = base.fork();
                    websearch.set_deny(Some(self.websearch_policy(key)));
                    Arc::new(websearch)
                })
                .clone(),
        )
    }

    /// The policy plugin's `websearch.transform` (a `post` plugin, so it applies after every other one): a web
    /// search provider is withheld when `websearch.use` denies its id (2.2.7), or, as it shares its integration's
    /// id, when `integration.use` denies that integration with its active account.
    fn websearch_policy(&self, key: &str) -> oc_tools::websearch::DenyFn {
        let (me, key, db) = (self.me.clone(), key.to_string(), self.db.clone());
        Arc::new(move |id: &str| {
            let Some(plugins) = me.upgrade() else {
                return false;
            };
            let statements = plugins.policies_at(&key);
            if statements.is_empty() {
                return false;
            }
            if !oc_config::policy::websearch_allowed(&statements, id) {
                return true;
            }
            let accounts = crate::policy::accounts(
                &crate::models::DbCredentials::all_of(&db).unwrap_or_default(),
            );
            crate::policy::integration_denied(&statements, &accounts, id)
        })
    }
}

#[cfg(test)]
mod tests;
