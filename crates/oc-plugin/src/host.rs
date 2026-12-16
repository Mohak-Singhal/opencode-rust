//! [`PluginHost`]: the API the core uses. Starts the sidecar lazily (only when a location needs a
//! package/local plugin), restarts it with backoff after a crash (replaying every location's last
//! load), mirrors the sidecar's registrations (hooks, transform domains, RPC ids, inventory) so
//! hot paths can skip IPC, and serves the sidecar's calls through [`PluginApi`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::aisdk::Streams;
use crate::api::PluginApi;
use crate::bun::BunResolver;
use crate::npm::Npm;
use crate::process::Sidecar;
use crate::protocol::{HookSpec, LocationRef, Operation};
use crate::supervisor::{self, InternalPlugins, Loaded, Resolution};

mod dispatch;
mod handler;
mod sidecar;

use handler::Handler;
#[cfg(test)]
use sidecar::periodic_update_loop;

/// The sidecar bundle, built by scripts/build-plugin-host.sh.
pub const HOST_JS: &str = include_str!("../host/dist/host.js");

/// Static configuration.
#[derive(Debug, Clone)]
pub struct HostOptions {
    /// `Global.bin` (`<cache>/bin`): Bun and the extracted bundle live here.
    pub bin: PathBuf,
    /// `Global.cache`: npm packages go to `<cache>/npm`.
    pub cache: PathBuf,
    /// Cross-process lock root (`Global.locks()`).
    pub locks: PathBuf,
    /// Working directory of the sidecar process.
    pub cwd: PathBuf,
    /// `ctx.app`: `{name, version, channel}`.
    pub app: Value,
}

impl HostOptions {
    pub fn from_global(global: &oc_util::global::Global, app: Value) -> Self {
        Self {
            bin: global.bin.clone(),
            cache: global.cache.clone(),
            locks: global.locks(),
            cwd: global.home.clone(),
            app,
        }
    }
}

/// Notifications for the core (`PluginHost::subscribe`).
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// Plugin transform registrations of these domains changed: rebuild them. `activation`: the change
    /// belongs to a [`PluginHost::load`] (its caller notifies for the whole activation, like a `State.batch`).
    DomainsChanged {
        location: LocationRef,
        domains: Vec<String>,
        activation: bool,
    },
    HooksChanged {
        location: LocationRef,
    },
    RpcChanged {
        location: LocationRef,
    },
    /// The plugin inventory changed (publish `plugin.updated`). `activation` as for `DomainsChanged`.
    PluginsChanged {
        location: LocationRef,
        activation: bool,
    },
    /// A local plugin source file to watch; on change, call `load` again for its locations.
    Watch {
        file: PathBuf,
    },
    /// The sidecar died; it will be restarted.
    Crashed {
        status: String,
    },
    /// The sidecar was restarted and every location reloaded; rebuild all plugin domains.
    Restarted,
}

/// Managed-policy check: true when `plugin:<target>` is denied.
/// Whether managed policy blocks a plugin: `(target, spec)` — what npm would
/// install, and the spec as written (2.5.1 #69172).
pub type BlockedFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;
/// Receives `context.progress(metadata)` calls of a plugin tool.
pub type ProgressFn = Arc<dyn Fn(Value) + Send + Sync>;
/// Told whether a plugin tool call is awaiting its stop (`Tool.Context.cancel`, 2.3.0): `true` on `tool.listen`,
/// `false` on `tool.unlisten`.
pub type ListenFn = Arc<dyn Fn(bool) + Send + Sync>;

/// Inputs of [`PluginHost::load`].
#[derive(Clone)]
pub struct LoadRequest {
    pub location: LocationRef,
    /// `Location.Info` JSON (`{directory, workspaceID?, project: {id, directory, canonical}}`), `ctx.location`.
    pub info: Value,
    /// Configured operations in order (discovered directory plugins first).
    pub operations: Vec<Operation>,
    pub internal: InternalPlugins,
    /// Managed policy: returns true when the unversioned target is denied (`plugin.use`).
    pub blocked: Option<BlockedFn>,
}

impl std::fmt::Debug for LoadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadRequest")
            .field("location", &self.location)
            .field("operations", &self.operations)
            .field("internal", &self.internal)
            .finish()
    }
}

/// Result of [`PluginHost::load`].
#[derive(Debug, Clone, Default)]
pub struct LoadResult {
    /// Enabled plugins in boot order (internal ids and packages) plus load failures.
    pub resolution: Resolution,
    /// Sidecar inventory: one `Plugin.Info` per activated package (boot order), then failures.
    pub packages: Vec<Value>,
}

impl LoadResult {
    /// Full `Plugin.Info` inventory in upstream order (active plugins in boot order, then
    /// failures); `builtin` gives the info of an internal id.
    pub fn inventory(&self, builtin: impl Fn(&str) -> Value) -> Vec<Value> {
        let mut out = Vec::new();
        for entry in &self.resolution.plugins {
            match entry {
                supervisor::Entry::Internal(id) => out.push(builtin(id)),
                supervisor::Entry::Package(p) => out.push(
                    self.packages.iter().find(|info| info.get("id").and_then(Value::as_str) == Some(p.id.as_str())).cloned().unwrap_or_else(|| {
                        json!({ "id": p.id, "source": p.source, "state": { "status": "active" }, "features": p.info_features() })
                    }),
                ),
            }
        }
        out.extend(self.resolution.failures.iter().cloned());
        out
    }
}

/// A runtime hook failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum HookError {
    /// `tool.execute.before` rejected the call with a `Tool.Error`.
    #[error("{message}")]
    Tool {
        message: String,
        metadata: Option<Value>,
        cause: Option<Box<(String, String)>>,
    },
    /// A hook declined (a permission it asserted was rejected, or a question was dismissed).
    #[error("{}", .0.message())]
    Declined(Decline),
    /// A hook defect (or the sidecar failed): upstream fails the operation.
    #[error("{0}")]
    Failed(String),
}

/// A decline that crossed the sidecar: upstream's `Permission.DeclinedError` or
/// `QuestionTool.CancelledError`, thrown directly or rethrown by a plugin wrapper and attached to the
/// `Tool.Error` it failed with (143807327). The session treats it as a decline, not a tool failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decline {
    /// The user rejected a permission request.
    Permission,
    /// The user dismissed a question.
    Question,
}

impl Decline {
    /// The error name a decline crosses the boundary with.
    pub fn name(&self) -> &'static str {
        match self {
            Decline::Permission => "Permission.DeclinedError",
            Decline::Question => "QuestionTool.CancelledError",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Decline::Permission => "The user declined this tool call",
            Decline::Question => "The user dismissed this question",
        }
    }

    /// A sidecar failure of type `declined` (`data.kind`).
    fn from_wire(kind: Option<&str>, data: Option<&Value>) -> Option<Decline> {
        if kind != Some("declined") {
            return None;
        }
        Some(
            match data.and_then(|d| d.get("kind")).and_then(Value::as_str) {
                Some("question") => Decline::Question,
                _ => Decline::Permission,
            },
        )
    }
}

/// A plugin tool failure (`Tool.Error`), or a defect.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    pub message: String,
    pub metadata: Option<Value>,
    /// True for `Tool.Error` (model-visible); false for defects and host failures.
    pub tool_error: bool,
    /// Set when the tool (or a native tool it wrapped) declined.
    pub declined: Option<Decline>,
    /// The session error upstream's `toSessionError` derives from the `Tool.Error`'s `error` cause, when it has
    /// one: `(type, message)` with type `permission.rejected`, `tool.execution` or `unknown`.
    pub cause: Option<Box<(String, String)>>,
}

/// The `data.cause` of a `tool.error` failure.
fn wire_cause(data: Option<&Value>) -> Option<(String, String)> {
    let cause = data?.get("cause")?;
    Some((
        cause.get("type")?.as_str()?.to_string(),
        cause.get("message")?.as_str()?.to_string(),
    ))
}

/// An RPC failure `{type, message, data?}`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct RpcFailure {
    pub kind: String,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcFailure {
    pub fn to_json(&self) -> Value {
        let mut out = json!({ "type": self.kind, "message": self.message });
        if let Some(data) = &self.data {
            out["data"] = data.clone();
        }
        out
    }
}

#[derive(Default)]
struct LocationState {
    reference: Option<LocationRef>,
    request: Option<LoadRequest>,
    in_sidecar: bool,
    running: IndexMap<String, Loaded>,
    hooks: Vec<HookSpec>,
    domains: HashSet<String>,
    revisions: HashMap<String, u64>,
    rpc: Vec<String>,
    inventory: Vec<Value>,
    interest: usize,
    /// `location.activate` requests in flight: the change notifications they send come before their response.
    activating: usize,
}

struct Inner {
    options: HostOptions,
    api: Arc<dyn PluginApi>,
    npm: Npm,
    bun: BunResolver,
    start: tokio::sync::Mutex<()>,
    sidecar: Mutex<Option<Arc<Sidecar>>>,
    locations: Mutex<HashMap<String, LocationState>>,
    progress: Mutex<HashMap<(String, String), ProgressFn>>,
    listen: Mutex<HashMap<(String, String), ListenFn>>,
    events: broadcast::Sender<HostEvent>,
    stopping: AtomicBool,
    attempts: Mutex<u32>,
    streams: Arc<Streams>,
}

/// The plugin host. Cheap to clone.
#[derive(Clone)]
pub struct PluginHost {
    inner: Arc<Inner>,
}

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Upstream `PluginUpdate.interval`: mutable plugin targets are checked once a day.
const PLUGIN_UPDATE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn mutable_plugin_target(target: &str) -> bool {
    matches!(
        crate::npm::parse(target),
        Some(
            crate::npm::Target::Registry { mutable: true, .. }
                | crate::npm::Target::Git { mutable: true, .. }
        )
    )
}

impl PluginHost {
    pub fn new(options: HostOptions, api: Arc<dyn PluginApi>) -> Self {
        let npm = Npm::new(&options.cache, options.locks.clone());
        let bun = BunResolver::new(options.bin.clone());
        let (events, _) = broadcast::channel(256);
        let inner = Arc::new(Inner {
            options,
            api,
            npm,
            bun,
            start: tokio::sync::Mutex::new(()),
            sidecar: Mutex::new(None),
            locations: Mutex::new(HashMap::new()),
            progress: Mutex::new(HashMap::new()),
            listen: Mutex::new(HashMap::new()),
            events,
            stopping: AtomicBool::new(false),
            attempts: Mutex::new(0),
            streams: Arc::default(),
        });
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(Inner::auto_update_loop(Arc::downgrade(&inner)));
        }
        Self { inner }
    }

    /// The running sidecar, started if needed.
    pub(crate) async fn sidecar(&self) -> Result<Arc<Sidecar>, String> {
        self.inner.ensure().await
    }

    /// The running sidecar, if any (never starts one).
    pub(crate) fn running(&self) -> Option<Arc<Sidecar>> {
        self.inner.current()
    }

    pub(crate) fn streams(&self) -> Arc<Streams> {
        self.inner.streams.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HostEvent> {
        self.inner.events.subscribe()
    }

    pub fn npm(&self) -> &Npm {
        &self.inner.npm
    }

    /// Resolves the Bun executable (env override or pinned download).
    pub async fn bun(&self) -> Result<PathBuf, String> {
        self.inner.bun.resolve().await
    }

    /// PID of the running sidecar.
    pub fn sidecar_pid(&self) -> Option<u32> {
        self.inner.current().and_then(|s| s.pid)
    }

    /// Whether the sidecar process is running.
    pub fn is_running(&self) -> bool {
        self.inner
            .sidecar
            .lock()
            .as_ref()
            .is_some_and(|s| s.is_alive())
    }
}

#[cfg(test)]
mod update_tests;
