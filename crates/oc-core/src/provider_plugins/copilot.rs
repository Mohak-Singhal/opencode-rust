//! The runtime half of the built-in `opencode.provider.github.copilot` plugin
//! (`packages/core/src/plugin/provider/github-copilot.ts`); the catalog transforms are in `oc_ai::catalog::copilot`.
//!
//! - **Loaded state** per location (`ProviderRefresh.start`): the active `github-copilot` OAuth connection's API
//!   base (the account's `/copilot_internal/user` endpoint, else the one stored at login), its token, and the
//!   account's live `/models` list, both through the process-wide [`SharedCache`]. Loaded when the location's
//!   catalog is first built (upstream: in the background when the plugin activates; here that first build waits
//!   for it), every 10 minutes, and on every `credential.switched` for the integration (the cached list at once,
//!   however old, then a forced load). Providers reload (`provider.updated`, `model.updated`) only when the
//!   loaded state changed.
//! - **`session.experimental.model.resolve`**: Copilot Auto. A session on the `auto` model is served by the model
//!   Copilot's router (`POST <base>/auto`) picks, kept until its token nears expiry, the session is compacted, or
//!   the account changes; when routing fails, the account's chat fallback.
//! - **`session.model.request`**: `X-Interaction-Type`, `X-Interaction-Id`, `x-initiator: agent` for background,
//!   compaction and subagent requests, and the Auto pick's `Copilot-Session-Token`.
//! - **`session.compaction`**: the request after a compaction routes Auto again.
//! - **`session.title`**: titles from the free utility model (`gpt-4o-mini`) when the account has it.
//! - **`session.http.request`**: the Copilot token as bearer and the Copilot headers on every request.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::catalog::copilot::{PROVIDER_ID, State};
use oc_ai::credentials::Integrations;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};

use crate::bus::Bus;
use crate::shared_cache::{FOREVER, INTERVAL, SharedCache};

mod account;
mod headers;
mod methods;

pub use headers::{http_request, interaction_type, model_request_headers, request_metadata};

/// The built-in plugin id (gated by the location's `plugins` configuration).
pub const PLUGIN_ID: &str = "opencode.provider.github.copilot";

/// Test-only: replaces `https://api.github.com` (and an enterprise's `https://api.<domain>`) for the account
/// lookup, so tests can serve `/copilot_internal/user` locally.
pub const GITHUB_API_OVERRIDE: &str = "OPENCODE_RS_TEST_GITHUB_API";

/// How long before its token expires an Auto pick is routed again, and how long a fallback pick is kept.
const AUTO_MARGIN_MS: i64 = 5 * 60_000;

/// The model Copilot's Auto router picked for a session (`routes`).
#[derive(Debug, Clone, PartialEq)]
struct AutoRoute {
    model: String,
    /// The account token the pick was made with: a pick belongs to the account that made it.
    account: String,
    /// The session token that unlocks the pick and its Auto discount (none for a fallback).
    token: Option<String>,
    /// Epoch milliseconds until which the pick is kept.
    until: i64,
}

struct Location {
    key: String,
    state: RwLock<State>,
    /// `lock`: one `apply` at a time.
    applying: tokio::sync::Mutex<()>,
    /// `loading` (FiberHandle): the running refresh or switch.
    loading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The initial load has run.
    initialized: tokio::sync::OnceCell<()>,
    integrations: Arc<Integrations>,
    /// The `github-copilot` provider's headers from the latest catalog (`providers.get(...).headers`).
    headers: RwLock<Option<IndexMap<String, String>>>,
    /// Auto picks by session.
    routes: Mutex<HashMap<String, AutoRoute>>,
    /// The 10-minute refresh timer.
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Location {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.get_mut().take() {
            timer.abort();
        }
        if let Some(loading) = self.loading.get_mut().take() {
            loading.abort();
        }
    }
}

/// The loaded locations running the plugin, with their integration registries (set by the server).
pub type LoadedLocations = Arc<
    dyn Fn() -> futures::future::BoxFuture<'static, Vec<(String, Arc<Integrations>)>> + Send + Sync,
>;

pub struct Copilot {
    locations: Mutex<HashMap<String, Arc<Location>>>,
    loaded: RwLock<Vec<LoadedLocations>>,
    http: reqwest::Client,
    user_agent: String,
    bus: Bus,
    cache: Arc<SharedCache>,
    /// [`GITHUB_API_OVERRIDE`] (or [`Copilot::set_github_api`]).
    github_api: RwLock<Option<String>>,
    subscribed: std::sync::Once,
    /// Bumped whenever a location's loaded state changes or a location is dropped: model catalogs
    /// built from an older state are stale.
    revision: std::sync::atomic::AtomicU64,
    me: Weak<Copilot>,
}

/// `App.useragent(ctx.app)`.
pub fn user_agent(version: &str) -> String {
    oc_ai::credentials::user_agent(
        oc_util::version::CHANNEL,
        version,
        oc_util::version::ARTIFACT,
    )
}

/// What one load found: the connection it was made for and the state.
struct Loaded {
    connection: Option<String>,
    state: State,
}

impl Copilot {
    pub fn new(bus: Bus, version: &str) -> Arc<Copilot> {
        Arc::new_cyclic(|me| Copilot {
            locations: Mutex::new(HashMap::new()),
            loaded: RwLock::new(Vec::new()),
            http: oc_util::http::client(),
            user_agent: user_agent(version),
            bus,
            cache: crate::shared_cache::GLOBAL.clone(),
            github_api: RwLock::new(
                std::env::var(GITHUB_API_OVERRIDE)
                    .ok()
                    .filter(|v| !v.is_empty()),
            ),
            subscribed: std::sync::Once::new(),
            revision: std::sync::atomic::AtomicU64::new(0),
            me: me.clone(),
        })
    }

    /// Adds a source of the loaded locations, where `credential.switched` finds those whose catalog was not built
    /// yet (upstream's plugin runs in every location from its activation, so each one reloads).
    pub fn add_loaded_locations(&self, loaded: LoadedLocations) {
        self.loaded.write().push(loaded);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            self.subscribe(&runtime);
        }
    }

    fn location(&self, key: &str, integrations: &Arc<Integrations>) -> Arc<Location> {
        self.locations
            .lock()
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(Location {
                    key: key.to_string(),
                    state: RwLock::new(State::default()),
                    applying: tokio::sync::Mutex::new(()),
                    loading: Mutex::new(None),
                    initialized: tokio::sync::OnceCell::new(),
                    integrations: integrations.clone(),
                    headers: RwLock::new(None),
                    routes: Mutex::new(HashMap::new()),
                    timer: Mutex::new(None),
                })
            })
            .clone()
    }

    /// The loaded state of location `key` (empty before the first load).
    pub fn state(&self, key: &str) -> State {
        self.locations
            .lock()
            .get(key)
            .map(|l| l.state.read().clone())
            .unwrap_or_default()
    }

    /// Called after the first catalog build of location `key` (and harmless later): remembers the
    /// provider headers and runs the initial load (upstream's `refresh()` at activation) once, then refreshes
    /// every 10 minutes. Returns whether that load changed the state, i.e. the catalog must be rebuilt.
    pub async fn register(
        &self,
        key: &str,
        integrations: &Arc<Integrations>,
        headers: Option<IndexMap<String, String>>,
    ) -> bool {
        let location = self.location(key, integrations);
        *location.headers.write() = headers;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            self.subscribe(&runtime);
        }
        if location.initialized.initialized() {
            return false;
        }
        let mut changed = false;
        location
            .initialized
            .get_or_init(|| async {
                let loaded = self.load(&location, INTERVAL, false).await;
                changed = self.apply(&location, loaded).await;
            })
            .await;
        self.start_timer(&location);
        changed
    }

    /// Drops a closed location's state (the plugin scope ends with it).
    pub fn close(&self, key: &str) {
        if self.locations.lock().remove(key).is_some() {
            self.bump();
        }
    }

    /// Changes whenever any location's loaded state changes (part of the catalog cache key).
    pub fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn bump(&self) {
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// `apply`: takes a loaded value unless its connection is no longer the active one or it equals the current
    /// state. Returns whether the state changed (the caller reloads the providers).
    async fn apply(&self, location: &Location, loaded: Loaded) -> bool {
        let _permit = location.applying.lock().await;
        let active = location
            .integrations
            .active(PROVIDER_ID)
            .await
            .ok()
            .flatten()
            .map(|c| c.key());
        if loaded.connection != active {
            return false;
        }
        let mut current = location.state.write();
        if *current == loaded.state {
            return false;
        }
        *current = loaded.state;
        drop(current);
        self.bump();
        true
    }

    /// `ctx.provider.reload()`: the Provider State notifies, then the Model State.
    fn reload(&self, location: &Location) {
        let at = Some(oc_schema::types::LocationRef {
            directory: location.key.clone(),
            workspace_id: None,
        });
        self.bus.publish("provider.updated", json!({}), at.clone());
        self.bus.publish("model.updated", json!({}), at);
    }

    /// Loads and applies, reloading the providers when the state changed (`reloadIfChanged`).
    async fn refresh(self: &Arc<Self>, location: &Arc<Location>, interval: Duration, force: bool) {
        let loaded = self.load(location, interval, force).await;
        if self.apply(location, loaded).await {
            self.reload(location);
        }
    }

    /// Every 10 minutes, a refresh unless a load already runs (`FiberHandle.run(..., { onlyIfMissing: true })`).
    fn start_timer(&self, location: &Arc<Location>) {
        let mut timer = location.timer.lock();
        if timer.is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let me = self.me.clone();
        let weak = Arc::downgrade(location);
        *timer = Some(runtime.spawn(async move {
            loop {
                tokio::time::sleep(INTERVAL).await;
                let (Some(copilot), Some(location)) = (me.upgrade(), weak.upgrade()) else {
                    return;
                };
                let mut loading = location.loading.lock();
                if loading.as_ref().is_some_and(|task| !task.is_finished()) {
                    continue;
                }
                let target = location.clone();
                *loading = Some(tokio::spawn(async move {
                    copilot.refresh(&target, INTERVAL, false).await
                }));
            }
        }));
    }

    /// `ProviderRefresh.switched`: after an account switch, applies the account's list from the cache at once,
    /// however old, while a forced load runs alongside and is applied when it finishes. With nothing cached the
    /// first step joins the forced load, so one request serves both. A switch replaces a waiting load.
    fn switched(self: &Arc<Self>, location: &Arc<Location>) {
        let copilot = self.clone();
        let target = location.clone();
        let task = tokio::spawn(async move {
            let forced = {
                let copilot = copilot.clone();
                let target = target.clone();
                tokio::spawn(async move { copilot.load(&target, INTERVAL, true).await })
            };
            copilot.refresh(&target, FOREVER, false).await;
            let _ = target.initialized.set(());
            if let Ok(fresh) = forced.await
                && copilot.apply(&target, fresh).await
            {
                copilot.reload(&target);
            }
        });
        if let Some(previous) = location.loading.lock().replace(task) {
            previous.abort();
        }
        self.start_timer(location);
    }

    /// `credential.switched` for `github-copilot` reloads every location: the ones whose catalog was built, and the
    /// other loaded ones running the plugin (whose load then counts as their initial one).
    fn subscribe(&self, runtime: &tokio::runtime::Handle) {
        let me = self.me.clone();
        let bus = self.bus.clone();
        self.subscribed.call_once(|| {
            let mut events = bus.subscribe();
            runtime.spawn(async move {
                loop {
                    let event = match events.recv().await {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    };
                    if event.kind != "credential.switched"
                        || event.data.get("integrationID").and_then(Value::as_str)
                            != Some(PROVIDER_ID)
                    {
                        continue;
                    }
                    let Some(copilot) = me.upgrade() else { return };
                    let sources = copilot.loaded.read().clone();
                    for loaded in sources {
                        for (key, integrations) in loaded().await {
                            copilot.location(&key, &integrations);
                        }
                    }
                    let locations: Vec<Arc<Location>> =
                        copilot.locations.lock().values().cloned().collect();
                    for location in locations {
                        copilot.switched(&location);
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests;
