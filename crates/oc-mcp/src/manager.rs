//! `McpManager`: the per-Location server registry and lifecycle
//! (`packages/core/src/mcp/index.ts`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::config::{ServerConfig, apply_codemode_defaults};
use crate::connection::Connection;
use crate::oauth::McpCredentialStore;
use crate::pool::McpPool;
use crate::protocol::ElicitationHandler;
use crate::types::{
    ClientInfo, McpEvent, Resource, ResourceCatalog, ResourceTemplate, ServerInfo, Status, Tool,
};

mod entry;
mod registry;

use entry::{Callbacks, Entry};

/// Errors surfaced by the registry (`MCP.NotFoundError`, `MCP.ToolCallError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManagerError {
    #[error("MCP server not found: {0}")]
    NotFound(String),
    #[error("{message}")]
    ToolCall {
        server: String,
        tool: String,
        message: String,
    },
    #[error("{0}")]
    Other(String),
}

/// `unavailable()` (`index.ts:65-76`).
pub fn unavailable_message(server: &str, status: &Status) -> String {
    match status {
        Status::Failed { error } => {
            format!("MCP server \"{server}\" is not connected: {error}. Reconnect it from /mcps.")
        }
        Status::NeedsAuth { error } => {
            format!("MCP server \"{server}\" needs authentication: {error}. Sign in from /mcps.")
        }
        Status::Disabled => format!("MCP server \"{server}\" is disabled."),
        _ => format!("MCP server \"{server}\" is not connected."),
    }
}

/// Why `subscribe` cannot follow a server's events (`MCP.EventsUnavailableError`, `MCP.NotFoundError`).
/// Experimental: MCP Events is a draft extension.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubscribeError {
    #[error("MCP server not found: {0}")]
    NotFound(String),
    #[error("{message}")]
    EventsUnavailable { server: String, message: String },
}

/// `Mcp.SubscriptionStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionStatus {
    Pending,
    Active,
    /// `reason`: `unavailable`, `rejected` or `terminated`; `error` `{code, message}` for the last two.
    Ended {
        reason: String,
        error: Option<Value>,
    },
}

impl SubscriptionStatus {
    fn kind(&self) -> &'static str {
        match self {
            SubscriptionStatus::Pending => "pending",
            SubscriptionStatus::Active => "active",
            SubscriptionStatus::Ended { .. } => "ended",
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            SubscriptionStatus::Ended { reason, error } => {
                let mut out = json!({ "status": "ended", "reason": reason });
                if let Some(error) = error {
                    out["error"] = error.clone();
                }
                out
            }
            other => json!({ "status": other.kind() }),
        }
    }
}

/// An event type of a server, followed onto the bus as `experimental.mcp.event` (`Mcp.Subscription`).
/// Experimental: MCP Events is a draft extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// The same for every subscribe to this server, event name and arguments, within this Location.
    pub id: String,
    pub server: String,
    pub name: String,
    pub arguments: Option<Value>,
    pub status: SubscriptionStatus,
    /// Where it resumes from: the last cursor the server sent.
    pub cursor: Option<String>,
}

/// A subscription and whether the server skipped events since it was last delivered one.
type Followed = Arc<Mutex<(Subscription, bool)>>;

/// `canonicalJson`: object keys sorted by UTF-16 code units, everything else as `JSON.stringify`.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        other => other.to_string(),
    }
}

/// A broken, silent or closed event stream reopens after a delay growing from a second to this cap (`EVENT_REOPEN`).
const EVENT_REOPEN_CAP: std::time::Duration = std::time::Duration::from_secs(30);

/// `String.prototype.localeCompare` approximation for ASCII names: case-insensitive first,
/// lowercase before uppercase on ties.
pub fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let la = a.to_lowercase();
    let lb = b.to_lowercase();
    la.cmp(&lb).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return match (x.is_lowercase(), y.is_lowercase()) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => x.cmp(&y),
                };
            }
        }
        a.len().cmp(&b.len())
    })
}

pub struct ManagerOptions {
    /// The Location directory (stdio cwd base, `roots/list`).
    pub directory: PathBuf,
    /// `{name:"opencode", version: app version}`.
    pub client_info: ClientInfo,
    pub credentials: Option<Arc<dyn McpCredentialStore>>,
    pub elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// The process's connection pool (`McpPool.Service`): servers with `pool: true` share one connection with every
    /// other Location that configures them identically. Without one, every server connects on its own.
    pub pool: Option<McpPool>,
    /// Whether this manager declares MCP Events and exposes events/subscriptions from servers that offer them.
    pub mcp_events: bool,
    /// Whether this manager opts in to the MCP Skills extension (SEP-2640).
    pub mcp_skills: bool,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            directory: PathBuf::new(),
            client_info: ClientInfo::default(),
            credentials: None,
            elicitation: None,
            pool: None,
            mcp_events: true,
            mcp_skills: false,
        }
    }
}

#[derive(Default)]
struct KeyedMutex {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl KeyedMutex {
    fn get(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    async fn lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.get(key).lock_owned().await
    }
}

/// How long a model call may wait for a server that is still connecting, counted from when it began
/// (`STARTUP_GRACE_MS`).
pub const STARTUP_GRACE: std::time::Duration = std::time::Duration::from_millis(2_000);

struct Inner {
    options: ManagerOptions,
    entries: Mutex<IndexMap<String, Arc<Entry>>>,
    locks: KeyedMutex,
    events: broadcast::Sender<McpEvent>,
    base: Mutex<IndexMap<String, ServerConfig>>,
    overrides: Mutex<IndexMap<String, Option<ServerConfig>>>,
    applied: Mutex<Option<IndexMap<String, ServerConfig>>>,
    reconcile_lock: tokio::sync::Mutex<()>,
    sink: Mutex<Option<EventSink>>,
    /// Set first by [`McpManager::shutdown`]: connections closing with the Location publish nothing and
    /// their callbacks never run, because clients re-fetch on MCP events, which would boot the Location
    /// straight back up (`mcp/index.ts` `callbacks`).
    closing: std::sync::atomic::AtomicBool,
    /// The tools the session tool registry lists ([`McpManager::registered_tools`]), once read.
    registered: Mutex<Option<Vec<Tool>>>,
    /// Bumped by every `ToolsChanged`; the registry reads the tools again once these settle.
    tools_changed: tokio::sync::watch::Sender<u64>,
    /// Experimental MCP Events subscriptions, by server, then id. Each streams while its server is connected.
    followed: Mutex<IndexMap<String, IndexMap<String, Followed>>>,
    /// The running stream of each subscription, by id.
    streams: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// Serializes `follows`, which runs on every status change.
    follows_lock: tokio::sync::Mutex<()>,
    /// Work tied to this Location's MCP service (see [`McpManager::spawn_scoped`]).
    scoped: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Client-hosted MCP servers attached over a connection the client opened, by name (see [`McpManager::attach`]).
    attached: Mutex<IndexMap<String, Vec<Arc<AttachedEntry>>>>,
    /// Attached connections lock separately so a configured server of the same name never contends.
    attached_locks: KeyedMutex,
    next_attached: std::sync::atomic::AtomicU64,
}

/// A client-hosted MCP server attached over a connection the client opened. Internal: never listed, never reconciled
/// against config, and removed entirely once its [`Attachment`] or connection closes. Connections attached under one
/// name stack; the most recent live one serves the name's tools.
struct AttachedEntry {
    id: u64,
    connection: Arc<Connection>,
    tools: Mutex<Vec<Tool>>,
}

/// Bounds re-listing the tools of an attached connection that takes over the top of its stack
/// (`FALLBACK_LIST_TIMEOUT`).
pub const FALLBACK_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// A client-hosted MCP server attached with [`McpManager::attach`]. It serves its name's tools until it is closed or
/// dropped, or its connection closes; then the most recent remaining connection under the name takes over.
pub struct Attachment {
    manager: Weak<Inner>,
    name: String,
    id: u64,
    done: bool,
}

impl Attachment {
    /// Detaches the connection and closes it, waiting for the fallback's tool list to settle.
    pub async fn close(mut self) {
        self.done = true;
        if let Some(inner) = self.manager.upgrade() {
            McpManager { inner }
                .detach_locked(&self.name, self.id)
                .await;
        }
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let (Some(inner), Ok(runtime)) = (
            self.manager.upgrade(),
            tokio::runtime::Handle::try_current(),
        ) else {
            return;
        };
        let (name, id) = (std::mem::take(&mut self.name), self.id);
        runtime.spawn(async move { McpManager { inner }.detach_locked(&name, id).await });
    }
}

/// How long `ToolsChanged` bursts settle before the session tool registry reads the tools again (`tool/mcp.ts`
/// `Stream.debounce("100 millis")`).
pub const TOOLS_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(100);

/// Receives every `mcp.*.changed` event synchronously, in publication order (see [`McpManager::on_event`]).
pub type EventSink = Arc<dyn Fn(&McpEvent) + Send + Sync>;

/// The MCP server registry for one Location. Cheap to clone.
#[derive(Clone)]
pub struct McpManager {
    inner: Arc<Inner>,
}

mod auth;
mod catalog;
mod connections;
mod events;

impl McpManager {
    pub fn new(options: ManagerOptions) -> Self {
        let (events, _) = broadcast::channel(1024);
        let (tools_changed, mut changes) = tokio::sync::watch::channel(0u64);
        let inner = Arc::new(Inner {
            options,
            entries: Mutex::new(IndexMap::new()),
            locks: KeyedMutex::default(),
            events,
            base: Mutex::new(IndexMap::new()),
            overrides: Mutex::new(IndexMap::new()),
            applied: Mutex::new(None),
            reconcile_lock: tokio::sync::Mutex::new(()),
            sink: Mutex::new(None),
            closing: Default::default(),
            registered: Mutex::new(None),
            tools_changed,
            followed: Mutex::new(IndexMap::new()),
            streams: Mutex::new(HashMap::new()),
            follows_lock: tokio::sync::Mutex::new(()),
            scoped: Mutex::new(Vec::new()),
            attached: Mutex::new(IndexMap::new()),
            attached_locks: KeyedMutex::default(),
            next_attached: Default::default(),
        });
        // `tool/mcp.ts`: after the initial registration, `ToolsChanged` bursts settle for 100 ms before the
        // registry reads the tools again.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&inner);
            runtime.spawn(async move {
                while changes.changed().await.is_ok() {
                    loop {
                        match tokio::time::timeout(TOOLS_DEBOUNCE, changes.changed()).await {
                            Ok(Ok(())) => continue,
                            Ok(Err(_)) => return,
                            Err(_) => break,
                        }
                    }
                    let Some(inner) = weak.upgrade() else { return };
                    let manager = McpManager { inner };
                    let tools = manager.tools();
                    *manager.inner.registered.lock() = Some(tools);
                }
            });
        }
        Self { inner }
    }

    /// Subscribes to `mcp.*.changed` events.
    pub fn subscribe(&self) -> broadcast::Receiver<McpEvent> {
        self.inner.events.subscribe()
    }

    /// Delivers every event to `sink` as it is published, before the broadcast subscribers see it. Upstream
    /// publishes on the bus directly, so the startup `pending` statuses precede whatever the caller
    /// publishes after [`McpManager::set_servers`] returns (the location boot's `*.updated` burst).
    pub fn on_event(&self, sink: EventSink) {
        *self.inner.sink.lock() = Some(sink);
    }

    fn closing(&self) -> bool {
        self.inner.closing.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// True once [`McpManager::shutdown`] began: the Location is going away.
    pub fn is_closing(&self) -> bool {
        self.closing()
    }

    fn publish(&self, event: McpEvent) {
        if self.closing() {
            return;
        }
        if matches!(event, McpEvent::ToolsChanged { .. }) {
            self.inner.tools_changed.send_modify(|n| *n += 1);
        }
        // Subscriptions start or stop with their server's status (a bus subscriber upstream).
        let follow = match &event {
            McpEvent::StatusChanged { server } if self.inner.options.mcp_events => {
                Some(server.clone())
            }
            _ => None,
        };
        let sink = self.inner.sink.lock().clone();
        if let Some(sink) = sink {
            sink(&event);
        }
        let _ = self.inner.events.send(event);
        if let Some(server) = follow {
            let this = self.clone();
            tokio::spawn(async move { this.follows(&server).await });
        }
    }

    fn entry(&self, name: &str) -> Option<Arc<Entry>> {
        self.inner.entries.lock().get(name).cloned()
    }

    fn require(&self, name: &str) -> Result<Arc<Entry>, ManagerError> {
        self.entry(name)
            .ok_or_else(|| ManagerError::NotFound(name.to_string()))
    }

    /// The effective server map: runtime overrides win, removed names are ignored, then the
    /// built-in codemode defaults apply.
    fn effective(&self) -> IndexMap<String, ServerConfig> {
        let overrides = self.inner.overrides.lock().clone();
        let mut servers: IndexMap<String, ServerConfig> = overrides
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
            .collect();
        for (name, config) in self.inner.base.lock().iter() {
            if servers.contains_key(name) || overrides.get(name).is_some_and(Option::is_none) {
                continue;
            }
            servers.insert(name.clone(), config.clone());
        }
        apply_codemode_defaults(&mut servers);
        servers
    }

    // ---- public interface -------------------------------------------------------------------    // ---- public interface -------------------------------------------------------------------

    /// `servers()`: `{name, status, title?, integrationID?}` sorted by name.
    pub fn servers(&self) -> Vec<ServerInfo> {
        let mut servers: Vec<ServerInfo> = self
            .inner
            .entries
            .lock()
            .iter()
            .map(|(name, entry)| ServerInfo {
                name: name.clone(),
                status: entry.status(),
                title: entry
                    .connection()
                    .and_then(|c| server_title(c.client().server_info())),
                integration_id: entry.integration_id.clone(),
            })
            .collect();
        servers.sort_by(|a, b| locale_cmp(&a.name, &b.name));
        servers
    }

    pub fn status(&self, server: &str) -> Option<Status> {
        self.entry(server).map(|e| e.status())
    }

    /// The OAuth integration id of a remote server (`None` for local servers or `oauth: false`).
    pub fn integration_id(&self, server: &str) -> Option<String> {
        self.entry(server).and_then(|e| e.integration_id.clone())
    }

    /// Waits until the server's first connect attempt has settled.
    pub async fn wait_ready(&self, server: &str) -> Result<(), ManagerError> {
        self.require(server)?.await_startup().await;
        Ok(())
    }

    /// `awaitStartup`: waits for servers that are still connecting, each until it settles or until its startup grace
    /// window ([`STARTUP_GRACE`] from when its attempt began) ends. Servers past their window never wait.
    pub async fn await_startup(&self) {
        let now = tokio::time::Instant::now();
        let waits: Vec<_> = self
            .inner
            .entries
            .lock()
            .values()
            .filter_map(|entry| {
                let state = entry.state.lock();
                if state.status != Some(Status::Pending) {
                    return None;
                }
                let attempt = state.attempt.as_ref()?;
                let deadline = attempt.started + STARTUP_GRACE;
                (deadline > now).then(|| (attempt.settled.subscribe(), deadline))
            })
            .collect();
        futures::future::join_all(waits.into_iter().map(|(mut settled, deadline)| async move {
            let _ = tokio::time::timeout_at(deadline, settled.wait_for(|done| *done)).await;
        }))
        .await;
    }

    /// `mcpTools.flush` (`tool/mcp.ts`): gives servers still connecting a bounded chance to finish
    /// ([`McpManager::await_startup`]), then brings the registered tools up to date without waiting for the debounced
    /// reload. Slow servers miss this step's tools and join once they publish a change.
    pub async fn flush(&self) {
        self.await_startup().await;
        let current = self.tools();
        let mut registered = self.inner.registered.lock();
        if registered.as_ref() != Some(&current) {
            *registered = Some(current);
        }
    }

    /// Runtime add/replace (not persisted); connects immediately.
    pub async fn add(&self, server: &str, config: ServerConfig) {
        self.inner
            .overrides
            .lock()
            .insert(server.to_string(), Some(config));
        self.reconcile().await;
    }

    /// Runs a requested lifecycle operation to the end even if its caller goes away, such as a client dropping the
    /// HTTP request (`transition`). Stopped halfway, a server stays `pending` after a cancelled connect, or
    /// `connected` with no connection after a cancelled disconnect.
    async fn transition<F, Fut>(&self, run: F) -> Result<(), ManagerError>
    where
        F: FnOnce(McpManager) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), ManagerError>> + Send + 'static,
    {
        tokio::spawn(run(self.clone()))
            .await
            .unwrap_or_else(|error| Err(ManagerError::Other(error.to_string())))
    }

    /// Stop + start; overrides `disabled` until restart.
    pub async fn connect(&self, server: &str) -> Result<(), ManagerError> {
        let server = server.to_string();
        self.transition(move |this| async move {
            let _guard = this.inner.locks.lock(&server).await;
            let entry = this.require(&server)?;
            entry.conn().stop().await;
            entry.conn().start().await;
            Ok(())
        })
        .await
    }

    /// Stop and mark `disabled` until reconnect.
    pub async fn disconnect(&self, server: &str) -> Result<(), ManagerError> {
        let server = server.to_string();
        self.transition(move |this| async move {
            let _guard = this.inner.locks.lock(&server).await;
            let entry = this.require(&server)?;
            entry.conn().stop().await;
            entry.set_status(Status::Disabled);
            this.publish(McpEvent::StatusChanged { server });
            Ok(())
        })
        .await
    }

    /// Removes the server until restart (credentials survive).
    pub async fn remove(&self, server: &str) -> Result<(), ManagerError> {
        self.require(server)?;
        self.inner.overrides.lock().insert(server.to_string(), None);
        self.reconcile().await;
        Ok(())
    }
}

#[derive(Default)]
struct AttachState {
    closed: AtomicBool,
    id: Mutex<Option<u64>>,
}

/// `toAttachedTools`: an attached client's tools, tagged with its name and without a Code Mode setting of their own.
fn attached_tools(name: &str, listed: Vec<serde_json::Map<String, Value>>) -> Vec<Tool> {
    listed
        .into_iter()
        .filter_map(|raw| Tool::from_raw(name, None, raw))
        .collect()
}

/// `mergeCatalogs`: resources by server, name, uri; templates by server, name, uriTemplate.
pub fn merge_catalogs(catalogs: Vec<ResourceCatalog>) -> ResourceCatalog {
    let mut resources: Vec<Resource> = catalogs.iter().flat_map(|c| c.resources.clone()).collect();
    let mut templates: Vec<ResourceTemplate> =
        catalogs.iter().flat_map(|c| c.templates.clone()).collect();
    resources.sort_by(|a, b| {
        locale_cmp(&a.server, &b.server)
            .then_with(|| locale_cmp(&a.name, &b.name))
            .then_with(|| locale_cmp(&a.uri, &b.uri))
    });
    templates.sort_by(|a, b| {
        locale_cmp(&a.server, &b.server)
            .then_with(|| locale_cmp(&a.name, &b.name))
            .then_with(|| locale_cmp(&a.uri_template, &b.uri_template))
    });
    ResourceCatalog {
        resources,
        templates,
    }
}

#[cfg(test)]
mod tests;

/// `client.getServerVersion()?.title?.trim() || undefined`: the display title a server reports in `serverInfo`.
pub fn server_title(server_info: Option<Value>) -> Option<String> {
    let title = server_info?.get("title")?.as_str()?.trim().to_string();
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod title_tests {
    use super::server_title;
    use serde_json::json;

    #[test]
    fn titles_are_trimmed_and_empty_ones_dropped() {
        assert_eq!(
            server_title(Some(
                json!({"name": "s", "version": "1", "title": "  Docs Server "})
            )),
            Some("Docs Server".into())
        );
        assert_eq!(
            server_title(Some(json!({"name": "s", "title": "   "}))),
            None
        );
        assert_eq!(server_title(Some(json!({"name": "s"}))), None);
        assert_eq!(server_title(None), None);
    }
}
