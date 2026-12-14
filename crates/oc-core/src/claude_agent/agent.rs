//! The plugin across locations: activation, catalog transforms, web search and the session registry.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use oc_ai::credentials::Integrations;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::catalog::{CATALOG_KEY, Catalog, ProviderPlugin};
use super::connection::{config_dirs, connection_env};
use super::location::{Kv, Location};
use super::{PROVIDER_ID, State, accounts, register_integration, sessions, transcripts, websearch};
use crate::bus::Bus;

/// The plugin across locations, with the process-wide session registry.
pub struct ClaudeAgent {
    pub(super) db: oc_storage::Database,
    bus: Bus,
    pub(super) plugins: Weak<crate::plugins::Plugins>,
    pub registry: Arc<sessions::Registry>,
    locations: Mutex<HashMap<String, Arc<Location>>>,
    subscribed: std::sync::Once,
    me: Weak<ClaudeAgent>,
}

impl ClaudeAgent {
    pub fn new(
        db: oc_storage::Database,
        bus: Bus,
        plugins: Weak<crate::plugins::Plugins>,
    ) -> Arc<ClaudeAgent> {
        Arc::new_cyclic(|me| ClaudeAgent {
            db,
            bus,
            plugins,
            registry: sessions::Registry::new(),
            locations: Mutex::new(HashMap::new()),
            subscribed: std::sync::Once::new(),
            me: me.clone(),
        })
    }

    pub fn location(&self, key: &str) -> Option<Arc<Location>> {
        self.locations.lock().get(key).cloned()
    }

    pub async fn websearch_provider(
        self: &Arc<Self>,
        key: &str,
    ) -> Option<Arc<dyn oc_tools::websearch::SearchProvider>> {
        let location = self.location(key)?;
        if !matches!(location.integrations.active(PROVIDER_ID).await, Ok(Some(_))) {
            return None;
        }
        Some(Arc::new(websearch::Provider::new(self.me.clone(), key)))
    }

    pub async fn search(
        self: &Arc<Self>,
        key: &str,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, String> {
        websearch::search(self, key, query).await
    }

    pub fn config_dirs(&self, key: &str) -> Vec<String> {
        let setting = self.plugins.upgrade().and_then(|plugins| {
            plugins.catalog(key).and_then(|catalog| {
                catalog.provider(PROVIDER_ID).and_then(|provider| {
                    provider
                        .settings
                        .as_ref()
                        .and_then(|settings| settings.get("configDir"))
                        .cloned()
                })
            })
        });
        let Some(setting) = setting else {
            return vec![];
        };
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let cwd = std::env::current_dir().ok();
        config_dirs(&setting, home.as_deref(), cwd.as_deref())
    }

    pub async fn run(
        self: &Arc<Self>,
        key: &str,
        ctx: &sessions::Context,
        request: sessions::Request,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        accounts::run(self, key, ctx, request, cancel).await
    }

    /// The plugin starts at a location (its first catalog build): the integration is registered, the
    /// saved catalog loaded, and without a saved list but with a connection the login check runs.
    pub async fn activate(&self, key: &str, integrations: &Arc<Integrations>) -> Arc<Location> {
        register_integration(integrations);
        if let Some(location) = self.location(key) {
            return location;
        }
        let saved = Catalog::decode(
            sessions::Storage::get(&Kv::new(self.db.clone()), CATALOG_KEY)
                .await
                .as_ref(),
        )
        .unwrap_or_default();
        let empty = saved.models.is_empty();
        let location = {
            let mut locations = self.locations.lock();
            if let Some(existing) = locations.get(key) {
                return existing.clone();
            }
            let location = Arc::new(Location {
                key: key.to_string(),
                integrations: integrations.clone(),
                state: watch::channel(State::Checking).0,
                catalog: RwLock::new(saved),
                refreshing: tokio::sync::Mutex::new(()),
                checked: Default::default(),
                owner: self.me.clone(),
            });
            locations.insert(key.to_string(), location.clone());
            location
        };
        self.registry.attach();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            self.subscribe(&runtime, key);
        }
        // Without a saved list there is no model to pick, so the first message that would fill it can never be sent.
        if empty && matches!(integrations.active(PROVIDER_ID).await, Ok(Some(_))) {
            let (location, owner) = (location.clone(), self.me.upgrade());
            tokio::spawn(async move {
                if let Some(owner) = owner {
                    location.refresh(&owner).await;
                }
            });
        }
        location
    }

    /// The location closed (its plugin scope ended).
    pub fn close(&self, key: &str) {
        if self.locations.lock().remove(key).is_some() {
            self.registry.detach();
        }
    }

    /// The catalog transform for location `key` (`None` before the plugin started there).
    pub fn provider_plugin(&self, key: &str) -> Option<ProviderPlugin> {
        self.location(key).map(|l| ProviderPlugin {
            catalog: l.catalog(),
        })
    }

    /// Part of the catalog cache key: the saved catalog the transform would add.
    pub fn fingerprint(&self, key: &str) -> String {
        self.location(key)
            .map(|l| serde_json::to_string(&l.catalog()).unwrap_or_default())
            .unwrap_or_default()
    }

    /// `ClaudeProvider.connection(ctx)`: the provider's settings, headers and body as environment.
    pub fn connection(&self, key: &str) -> Vec<(String, String)> {
        let Some(plugins) = self.plugins.upgrade() else {
            return vec![];
        };
        let Some(catalog) = plugins.catalog(key) else {
            return vec![];
        };
        let Some(provider) = catalog.provider(PROVIDER_ID) else {
            return vec![];
        };
        let headers = provider
            .headers
            .as_ref()
            .map(|h| serde_json::to_value(h).unwrap_or(Value::Null));
        let body = provider.body.as_ref().map(|b| Value::Object(b.clone()));
        connection_env(provider.settings.as_ref(), headers.as_ref(), body.as_ref())
    }

    pub(super) fn provider_reload(&self, key: &str) {
        if let Some(plugins) = self.plugins.upgrade() {
            plugins.provider_reload(key);
        }
    }

    /// `credential.switched` for `claude-agent` checks again at every location; a session that stopped
    /// running starts its parked turn's idle timer.
    fn subscribe(&self, runtime: &tokio::runtime::Handle, key: &str) {
        let me = self.me.clone();
        let bus = self.bus.clone();
        let context = self.context(key);
        self.subscribed.call_once(|| {
            let mut events = bus.subscribe();
            runtime.spawn(async move {
                loop {
                    let event = match events.recv().await {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    };
                    let Some(owner) = me.upgrade() else { return };
                    match event.kind.as_str() {
                        "credential.switched"
                            if event.data.get("integrationID").and_then(Value::as_str)
                                == Some(PROVIDER_ID) =>
                        {
                            let locations: Vec<Arc<Location>> =
                                owner.locations.lock().values().cloned().collect();
                            for location in locations {
                                let owner = owner.clone();
                                let key = location.key.clone();
                                tokio::spawn(async move {
                                    location.refresh(&owner).await;
                                    if let Some(plugins) = owner.plugins.upgrade() {
                                        plugins.search_providers(&key).await;
                                    }
                                });
                            }
                        }
                        "session.deleted" => {
                            if let Some(id) = event.data.get("sessionID").and_then(Value::as_str)
                                && let Some(context) = context.as_ref()
                            {
                                owner.registry.remove(context, id).await;
                                context.storage.remove(&format!("accounts/{id}")).await;
                            }
                        }
                        "session.execution.succeeded"
                        | "session.execution.failed"
                        | "session.execution.interrupted" => {
                            if let Some(id) = event.data.get("sessionID").and_then(Value::as_str) {
                                owner.registry.idle(id);
                            }
                        }
                        _ => {}
                    }
                }
            });
        });
    }

    /// The request context of location `key`.
    pub fn context(&self, key: &str) -> Option<sessions::Context> {
        let location = self.location(key)?;
        Some(sessions::Context {
            io: Arc::new(transcripts::RealIo::new(self.plugins.clone())),
            storage: Arc::new(Kv::new(self.db.clone())),
            reporter: location,
            directory: key.to_string(),
        })
    }
}
