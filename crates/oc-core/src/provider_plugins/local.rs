//! The local model discovery plugins `opencode.provider.lmstudio`, `opencode.provider.ollama` and
//! `opencode.provider.vllm` (`packages/core/src/plugin/provider/{local,lmstudio,ollama,vllm}.ts`); their provider
//! transform is `oc_ai::catalog::local`.
//!
//! Each plugin runs per location from the location's boot: it asks its server for the models it serves right away,
//! then every 30 seconds, and again when the location's configuration changes the provider's `baseURL` or `apiKey`
//! (`config.updated`), and when the integration's active credential switches (`credential.switched`). Without a
//! configured `baseURL` it asks the default origin (LM Studio `http://127.0.0.1:1234`, Ollama
//! `http://127.0.0.1:11434`, vLLM `http://127.0.0.1:8000`). Every request has a 15 second limit (remote and tunnelled
//! hosts can take seconds to connect) and carries `Authorization: Bearer <key>`: the key of the integration's active
//! connection (saved with `/connect`, or its env variable) when it has one, else the configured `apiKey`. A
//! discovery made through the integration's connection keeps the integration.
//!
//! - LM Studio: `GET <root>/api/v1/models`, the `llm` and `decision` models (`/v1` and `/api/v1` suffixes of the base
//!   URL are stripped to find the root); a decision model's context may be `null`, and `has_vision_adapter` marks
//!   image input when `capabilities` doesn't say.
//! - Ollama: `GET <root>/api/tags`, then `POST <root>/api/show` for each model (4 at a time, cached by digest), the
//!   ones with the `completion` capability (`/v1` and `/api` suffixes stripped).
//! - vLLM: `GET <root>/health`, then `GET <root>/v1/models`, the models `owned_by` `vllm`.
//!
//! An answer that changed the inventory reloads the integrations and providers (`integration.updated` when the
//! integration list changed, `provider.updated`, `model.updated`). A failed request keeps the last inventory; an
//! empty answer restores the models.dev definition. Answers are cached per server root and API key for the
//! refresh interval across locations (one request at a time per server root, so an unresponsive host doesn't delay
//! another). A failure at a configured `baseURL` is logged as a warning once per outage; a failure of a source that
//! a reload replaced meanwhile is dropped.
//!
//! Upstream's plugins start inside the boot's `State.batch`, so an inventory a server answers at once is part of the
//! boot's notifications: the server's boot waits up to 250 ms for the first round ([`LocalProviders::first_round`]),
//! and what comes before [`LocalProviders::booted`] announces nothing of its own. A configuration reload is followed
//! after the reloaded location announced itself ([`LocalProviders::reconfigure`]), and each reload's notifications
//! are published before the plugin goes on, so the integration list compares with the state at that point.
//!
//! Discovery runs only in a server ([`LocalProviders::enable`]); [`ORIGIN_OVERRIDE`] replaces the default origins
//! for tests.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use oc_ai::catalog::local::{Kind, LocalModel, Source, configured, fold_settings};
use oc_config::schema::Entry;
use parking_lot::{Mutex, RwLock};
use serde_json::{Map, Value};

use crate::bus::Bus;

mod discovery;
mod refresh;

use discovery::index;

/// Test-only: replaces the default origins, so tests never reach a real server on 1234, 11434 or 8000. Either one
/// origin for all three plugins (`http://127.0.0.1:9`), `off` (no default discovery), or per provider
/// (`lmstudio=http://127.0.0.1:9,ollama=off`; providers left out keep their default).
pub const ORIGIN_OVERRIDE: &str = "OPENCODE_RS_TEST_LOCAL_PROVIDER_ORIGIN";

/// How often each plugin asks again.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// The limit of every discovery request.
const TIMEOUT: Duration = Duration::from_secs(15);

/// The default origins with [`ORIGIN_OVERRIDE`] applied (`None`: no default discovery).
fn default_origins(value: Option<&str>) -> [Option<String>; 3] {
    let mut out = Kind::ALL.map(|k| Some(k.origin().to_string()));
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return out;
    };
    let parse = |v: &str| (v != "off").then(|| v.to_string());
    if !value.contains('=') {
        return Kind::ALL.map(|_| parse(value));
    }
    for part in value.split(',') {
        let Some((id, origin)) = part.split_once('=') else {
            continue;
        };
        if let Some(kind) = Kind::from_provider_id(id.trim()) {
            out[index(kind)] = parse(origin.trim());
        }
    }
    out
}

/// A server root's last answer (`discovery` in local.ts).
struct Cached {
    checked: Instant,
    api_key: Option<String>,
    models: Option<Vec<Value>>,
}

/// Ollama's `/api/show` answers per root, kept while the model's digest is unchanged.
struct Shows {
    api_key: Option<String>,
    entries: HashMap<String, (String, Value)>,
}

/// What one plugin shares across its locations (module state in upstream).
#[derive(Default)]
struct Shared {
    /// One lock per server root, so an unresponsive host does not delay discovery of another.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    discovery: Mutex<HashMap<String, Cached>>,
    shows: Mutex<HashMap<String, Shows>>,
}

// ------------------------------------------------------------------------------------------------ locations

/// One plugin at one location.
struct Slot {
    source: RwLock<Arc<Source>>,
    /// The last inventory: the decoded items and whether they were discovered through the integration's connection
    /// (compared to detect a change), and their models.
    loaded: RwLock<Loaded>,
    /// The current outage was reported.
    failing: AtomicBool,
}

#[derive(Default, Clone)]
struct Loaded {
    items: Vec<Value>,
    connected: bool,
    models: Vec<LocalModel>,
}

struct Location {
    key: String,
    entries: RwLock<Vec<Entry>>,
    slots: [Slot; 3],
    /// One plugin applies a change at a time (its reload compares with what the location announced before).
    applying: tokio::sync::Mutex<()>,
    started: AtomicBool,
    /// The location's boot has not announced itself yet: an inventory found meanwhile is part of the boot's
    /// notifications (upstream's plugins activate inside the boot's `State.batch`).
    booting: AtomicBool,
    /// How many plugins finished their first round.
    first_round: tokio::sync::watch::Sender<usize>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Drop for Location {
    fn drop(&mut self) {
        for task in self.tasks.get_mut().drain(..) {
            task.abort();
        }
    }
}

/// The three plugins across locations.
pub struct LocalProviders {
    bus: Bus,
    plugins: Weak<crate::plugins::Plugins>,
    http: reqwest::Client,
    enabled: AtomicBool,
    /// The server reloads a location's services after `config.updated` and calls [`LocalProviders::reconfigure`]
    /// once that reload announced itself; otherwise the plugins follow `config.updated` themselves.
    follow_rebuilds: AtomicBool,
    interval: RwLock<Duration>,
    origins: RwLock<[Option<String>; 3]>,
    shared: [Shared; 3],
    locations: Mutex<HashMap<String, Arc<Location>>>,
    /// Each location's integration registry, where the active connection is read.
    integrations: Mutex<HashMap<String, Arc<oc_ai::credentials::Integrations>>>,
    /// models.dev, for the env variables of an integration the location's registry doesn't hold yet.
    models_dev: RwLock<Option<Arc<oc_ai::catalog::models_dev::ModelsDev>>>,
    subscribed: std::sync::Once,
    me: Weak<LocalProviders>,
}

/// The provider settings each config document sets for `provider_id` (`providers[id].settings`).
fn settings_of(entries: &[Entry], provider_id: &str) -> Option<Map<String, Value>> {
    let documents: Vec<Option<Map<String, Value>>> = entries
        .iter()
        .map(|entry| match entry {
            Entry::Document { info, .. } => info
                .providers
                .as_ref()
                .and_then(|p| serde_json::to_value(p).ok())
                .and_then(|p| {
                    p.get(provider_id)
                        .and_then(|p| p.get("settings"))
                        .and_then(Value::as_object)
                        .cloned()
                }),
            Entry::Directory { .. } => None,
        })
        .collect();
    fold_settings(documents.iter().map(Option::as_ref))
}

impl LocalProviders {
    pub fn new(bus: Bus, plugins: Weak<crate::plugins::Plugins>) -> Arc<LocalProviders> {
        Arc::new_cyclic(|me| LocalProviders {
            bus,
            plugins,
            http: oc_util::http::client(),
            enabled: AtomicBool::new(false),
            follow_rebuilds: AtomicBool::new(false),
            interval: RwLock::new(INTERVAL),
            origins: RwLock::new(default_origins(
                std::env::var(ORIGIN_OVERRIDE).ok().as_deref(),
            )),
            shared: Default::default(),
            locations: Mutex::new(HashMap::new()),
            integrations: Mutex::new(HashMap::new()),
            models_dev: RwLock::new(None),
            subscribed: std::sync::Once::new(),
            me: me.clone(),
        })
    }

    /// Discovery runs in this process (a server): locations that boot from now on start their plugins.
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::SeqCst);
    }

    /// Configuration reloads arrive through [`LocalProviders::reconfigure`] instead of `config.updated`.
    pub fn follow_rebuilds(&self) {
        self.follow_rebuilds.store(true, Ordering::SeqCst);
    }

    /// Test-only: how often the plugins ask again.
    pub fn set_interval(&self, interval: Duration) {
        *self.interval.write() = interval;
    }

    /// Test-only: the default origin of `kind` (`None`: no default discovery).
    pub fn set_default_origin(&self, kind: Kind, origin: Option<String>) {
        self.origins.write()[index(kind)] = origin;
    }

    /// The integration registry of location `key` (set by [`crate::models::Models`]).
    pub fn register(&self, key: &str, integrations: Arc<oc_ai::credentials::Integrations>) {
        self.integrations
            .lock()
            .insert(key.to_string(), integrations);
    }

    pub fn unregister(&self, key: &str) {
        self.integrations.lock().remove(key);
    }

    pub fn set_models_dev(&self, models_dev: Arc<oc_ai::catalog::models_dev::ModelsDev>) {
        *self.models_dev.write() = Some(models_dev);
    }

    /// Test-only: whether the plugin of `kind` at location `key` reported its current outage.
    pub fn failing(&self, key: &str, kind: Kind) -> bool {
        self.location(key)
            .is_some_and(|l| l.slots[index(kind)].failing.load(Ordering::SeqCst))
    }

    /// `activeCredential(ctx, providerID)`: whether the integration has an active connection, and its key when the
    /// connection resolves to one. The integration exists unless the plugin removed it (models loaded without a
    /// connection); the location's registry only learns that at its next catalog build, so its env variables are
    /// read from models.dev while the registry doesn't hold it.
    async fn active_credential(
        &self,
        key: &str,
        kind: Kind,
        slot: &Slot,
    ) -> (bool, Option<String>) {
        use oc_ai::credentials::CredentialValue;
        let id = kind.provider_id();
        let integrations = self.integrations.lock().get(key).cloned();
        if let Some(integrations) = &integrations
            && let Some(connection) = integrations.active(id).await.ok().flatten()
        {
            let key = match integrations.resolve(&connection).await.ok().flatten() {
                Some(CredentialValue::Key { key, .. }) => Some(key),
                _ => None,
            };
            return (true, key);
        }
        let exists = {
            let loaded = slot.loaded.read();
            loaded.models.is_empty() || loaded.connected
        };
        let registered = integrations
            .as_ref()
            .is_some_and(|i| i.refs().iter().any(|r| r.id == id));
        if !exists || registered {
            return (false, None);
        }
        let models_dev = self.models_dev.read().clone();
        let snapshots = match models_dev {
            Some(ref m) => {
                if let Some(cached) = m.cached() {
                    Some(cached)
                } else if std::env::var_os("OPENCODE_MODELS_PATH").is_some_and(|v| !v.is_empty()) {
                    m.get().await.ok()
                } else {
                    None
                }
            }
            None => None,
        };
        let env_value = match snapshots {
            Some(snapshots) => snapshots
                .iter()
                .find(|s| s.info.id == id)
                .map(|s| s.environment.as_slice())
                .unwrap_or_default()
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty())),
            None => bundled_local_env(kind)
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty())),
        };
        match env_value {
            Some(value) => (true, Some(value)),
            None => (false, None),
        }
    }

    fn source(&self, kind: Kind, entries: &[Entry]) -> Source {
        let origin = self.origins.read()[index(kind)].clone();
        configured(
            kind,
            settings_of(entries, kind.provider_id()).as_ref(),
            origin.as_deref(),
        )
    }

    fn location(&self, key: &str) -> Option<Arc<Location>> {
        self.locations.lock().get(key).cloned()
    }

    /// The location's configuration (at its load and at every reload, before `config.updated`).
    pub fn observe(&self, key: &str, entries: &[Entry]) {
        let mut locations = self.locations.lock();
        if let Some(location) = locations.get(key) {
            *location.entries.write() = entries.to_vec();
            return;
        }
        let slot = |kind: Kind| Slot {
            source: RwLock::new(Arc::new(self.source(kind, entries))),
            loaded: RwLock::new(Loaded::default()),
            failing: AtomicBool::new(false),
        };
        locations.insert(
            key.to_string(),
            Arc::new(Location {
                key: key.to_string(),
                entries: RwLock::new(entries.to_vec()),
                slots: Kind::ALL.map(slot),
                applying: tokio::sync::Mutex::new(()),
                started: AtomicBool::new(false),
                booting: AtomicBool::new(false),
                first_round: tokio::sync::watch::channel(0).0,
                tasks: Mutex::new(Vec::new()),
            }),
        );
    }

    /// The location starts booting: the plugins start, and what they find before [`LocalProviders::booted`] is
    /// announced by the boot itself.
    pub fn boot(&self, key: &str) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        if let Some(location) = self.location(key)
            && !location.started.load(Ordering::SeqCst)
        {
            location.booting.store(true, Ordering::SeqCst);
        }
        self.start(key);
    }

    /// Waits (at most `budget`) until every plugin of a booting location finished its first round, so what a
    /// server answering at once serves is part of the boot's notifications.
    pub async fn first_round(&self, key: &str, budget: Duration) {
        let Some(location) = self
            .location(key)
            .filter(|l| l.booting.load(Ordering::SeqCst))
        else {
            return;
        };
        let mut rx = location.first_round.subscribe();
        let _ = tokio::time::timeout(budget, rx.wait_for(|n| *n >= Kind::ALL.len())).await;
    }

    /// The location announced its boot: later changes announce themselves.
    pub async fn booted(&self, key: &str) {
        if let Some(location) = self.location(key) {
            let _applying = location.applying.lock().await;
            location.booting.store(false, Ordering::SeqCst);
        }
        self.start(key);
    }

    /// The location's configuration reload announced itself: each plugin whose endpoint or key changed reloads.
    pub fn reconfigure(&self, key: &str) {
        let Some(location) = self
            .location(key)
            .filter(|l| l.started.load(Ordering::SeqCst))
        else {
            return;
        };
        let Some(me) = self.me.upgrade() else { return };
        for kind in Kind::ALL {
            let (me, location) = (me.clone(), location.clone());
            tokio::spawn(async move { me.config_reload(&location, kind).await });
        }
    }

    /// The location booted: each plugin asks its server now, then every interval.
    pub fn start(&self, key: &str) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let Some(location) = self.location(key) else {
            return;
        };
        if location.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.subscribe(&runtime);
        let mut tasks = location.tasks.lock();
        for kind in Kind::ALL {
            let (me, weak) = (self.me.clone(), Arc::downgrade(&location));
            tasks.push(runtime.spawn(async move {
                let mut first = true;
                loop {
                    let (Some(me), Some(location)) = (me.upgrade(), weak.upgrade()) else {
                        return;
                    };
                    me.refresh(&location, kind).await;
                    if std::mem::take(&mut first) {
                        location.first_round.send_modify(|n| *n += 1);
                    }
                    let interval = *me.interval.read();
                    drop((me, location));
                    tokio::time::sleep(interval).await;
                }
            }));
        }
    }

    /// The location closed: its plugins stop.
    pub fn close(&self, key: &str) {
        self.locations.lock().remove(key);
    }
}

/// Environment variable names for local discovery providers from the bundled models.dev snapshot,
/// avoiding decoding the full snapshot solely for an initial credential check.
fn bundled_local_env(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::LmStudio => &["LMSTUDIO_API_KEY"],
        Kind::Ollama | Kind::Vllm => &[],
    }
}

#[cfg(test)]
mod tests;
