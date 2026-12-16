//! The runtime half of the built-in `opencode.provider.litellm` plugin
//! (`packages/core/src/plugin/provider/litellm.ts`, 2.5.1); the catalog
//! transform is in `oc_ai::catalog::litellm`, the sign-in flow in
//! `oc_ai::credentials::flows::litellm`.
//!
//! Loaded state per location (`ProviderRefresh.start`): model discovery
//! against the configured proxy (`/v1/model/info` with `/v1/models`
//! fallback) through the process-wide [`SharedCache`], every 10 minutes
//! and on credential/config changes. A renewal refusal marks the
//! connection `needs_auth` and keeps the previous model list. The named
//! identity branch of upstream's load is deferred with the identities
//! feature (flag off upstream ⇒ connection/settings auth, as here).

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::catalog::litellm::State;
use oc_ai::credentials::{CredentialValue, Integrations};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};

use crate::bus::Bus;
use crate::shared_cache::{FOREVER, INTERVAL, SharedCache};

mod discovery;

pub use discovery::fetch_models;

/// The built-in plugin id (gated by the location's `plugins` configuration).
pub const PLUGIN_ID: &str = "opencode.provider.litellm";

/// The value a load applies: its cache key plus the discovered state.
#[derive(Debug, Clone, PartialEq)]
struct LoadedState {
    cache_key: String,
    state: State,
}

/// What one load found: the connection it was made for and the disposition
/// of its value (keep current / clear / set).
struct Loaded {
    connection: Option<String>,
    value: Option<Option<LoadedState>>,
}

struct Location {
    key: String,
    entries: RwLock<Vec<oc_config::schema::Entry>>,
    integrations: RwLock<Option<Arc<Integrations>>>,
    identities: RwLock<Option<Arc<crate::identity::IdentityService>>>,
    state: RwLock<Option<LoadedState>>,
    applying: tokio::sync::Mutex<()>,
    loading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    initialized: tokio::sync::OnceCell<()>,
    inputs: Mutex<Option<String>>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

pub struct LiteLLM {
    locations: Mutex<HashMap<String, Arc<Location>>>,
    http: reqwest::Client,
    user_agent: String,
    bus: Bus,
    cache: Arc<SharedCache>,
    subscribed: std::sync::Once,
    /// Bumped whenever a location's loaded state changes or a location is dropped.
    revision: std::sync::atomic::AtomicU64,
    me: Weak<LiteLLM>,
}

/// The folded `providers.litellm` configuration (`readConfigured`).
#[derive(Default)]
struct Configured {
    settings_base_url: Option<String>,
    settings_api_key: Option<String>,
    headers: IndexMap<String, String>,
    env_names: Vec<String>,
    /// The last configured `identity` naming an entry in `identities`.
    identity: Option<String>,
}

fn read_configured(entries: &[oc_config::schema::Entry]) -> Configured {
    let mut configured = Configured::default();
    for (id, provider) in oc_config::fold::configured_providers(entries) {
        if id.as_str() != oc_ai::catalog::litellm::PROVIDER_ID {
            continue;
        }
        if let Some(settings) = &provider.settings {
            if let Some(base) = settings.rest.get("baseURL").and_then(Value::as_str) {
                configured.settings_base_url = Some(base.to_string());
            }
            if let Some(key) = settings.rest.get("apiKey").and_then(Value::as_str) {
                configured.settings_api_key = Some(key.to_string());
            }
        }
        if let Some(headers) = &provider.headers {
            for (k, v) in headers {
                configured.headers.insert(k.clone(), v.clone());
            }
        }
        if let Some(names) = &provider.env {
            configured.env_names.extend(names.iter().cloned());
        }
        if provider.identity.is_some() {
            configured.identity = provider.identity.clone();
        }
    }
    configured
}

impl Configured {
    /// `requestAuth` (minus the catalog-provider fallback): configured env
    /// names first, then the configured settings key.
    fn request_api_key(&self) -> Option<String> {
        self.env_names
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .filter(|v| !v.is_empty())
            .or_else(|| self.settings_api_key.clone().filter(|v| !v.is_empty()))
    }
}

fn headers_json(headers: &IndexMap<String, String>) -> String {
    serde_json::to_string(&Value::Object(
        headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect(),
    ))
    .unwrap_or_default()
}

impl LiteLLM {
    pub fn new(bus: Bus, version: &str) -> Arc<LiteLLM> {
        Arc::new_cyclic(|me| LiteLLM {
            locations: Mutex::new(HashMap::new()),
            http: oc_util::http::client(),
            user_agent: crate::provider_plugins::copilot::user_agent(version),
            bus,
            cache: crate::shared_cache::GLOBAL.clone(),
            subscribed: std::sync::Once::new(),
            revision: std::sync::atomic::AtomicU64::new(0),
            me: me.clone(),
        })
    }

    fn location(&self, key: &str, integrations: Option<Arc<Integrations>>) -> Arc<Location> {
        let mut locations = self.locations.lock();
        let location = locations.entry(key.to_string()).or_insert_with(|| {
            Arc::new(Location {
                key: key.to_string(),
                entries: RwLock::new(Vec::new()),
                integrations: RwLock::new(None),
                identities: RwLock::new(None),
                state: RwLock::new(None),
                applying: tokio::sync::Mutex::new(()),
                loading: Mutex::new(None),
                initialized: tokio::sync::OnceCell::new(),
                inputs: Mutex::new(None),
                timer: Mutex::new(None),
            })
        });
        if let Some(integrations) = integrations {
            *location.integrations.write() = Some(integrations);
        }
        location.clone()
    }

    /// The loaded state of location `key` (empty before the first load).
    pub fn state(&self, key: &str) -> State {
        self.locations
            .lock()
            .get(key)
            .and_then(|l| l.state.read().clone())
            .map(|loaded| loaded.state)
            .unwrap_or_default()
    }

    /// Remembers the location's config entries (`observe`): a changed
    /// inputs fingerprint reloads the providers and refreshes discovery.
    pub fn observe(&self, key: &str, entries: &[oc_config::schema::Entry]) {
        let location = self.location(key, None);
        *location.entries.write() = entries.to_vec();
        let Some(integrations) = location.integrations.read().clone() else {
            return;
        };
        let configured = read_configured(entries);
        let Some(runtime) = tokio::runtime::Handle::try_current().ok() else {
            return;
        };
        let me = self.me.clone();
        runtime.spawn(async move {
            let Some(litellm) = me.upgrade() else { return };
            let inputs = litellm.inputs(&location, &integrations, &configured).await;
            let changed = {
                let mut watched = location.inputs.lock();
                if watched.as_deref() == Some(inputs.as_str()) {
                    false
                } else {
                    *watched = Some(inputs);
                    true
                }
            };
            if !changed {
                return;
            }
            litellm.reload(&location);
            litellm.refresh(&location, INTERVAL, false).await;
        });
    }

    /// Called after the first catalog build of location `key` (and harmless
    /// later): runs the initial load once, then refreshes every 10 minutes.
    /// Returns whether that load changed the state.
    pub async fn register(&self, key: &str, integrations: &Arc<Integrations>) -> bool {
        let location = self.location(key, Some(integrations.clone()));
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
        let removed = self.locations.lock().remove(key);
        if let Some(location) = removed {
            if let Some(timer) = location.timer.lock().take() {
                timer.abort();
            }
            if let Some(loading) = location.loading.lock().take() {
                loading.abort();
            }
            self.bump();
        }
    }

    /// Changes whenever any location's loaded state changes (part of the
    /// catalog cache key).
    pub fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn bump(&self) {
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    async fn inputs(
        &self,
        location: &Location,
        integrations: &Arc<Integrations>,
        configured: &Configured,
    ) -> String {
        let connection_key = integrations
            .active(oc_ai::catalog::litellm::INTEGRATION_ID)
            .await
            .ok()
            .flatten()
            .map(|c| c.key());
        let named = oc_config::flag::enabled(&location.entries.read(), "identities")
            .then(|| configured.identity.clone())
            .flatten();
        [
            oc_ai::credentials::flows::litellm::resolve_root(
                configured.settings_base_url.as_deref(),
            )
            .unwrap_or_default(),
            named.unwrap_or_default(),
            connection_key.unwrap_or_default(),
            crate::shared_cache::fingerprint(configured.request_api_key().as_deref().unwrap_or("")),
            crate::shared_cache::fingerprint(&headers_json(&configured.headers)),
        ]
        .join(":")
    }

    /// The location's identity service, built once from its integrations'
    /// credential store (token resolution needs the store; the integrations
    /// registry already owns it).
    fn identity_service(
        &self,
        location: &Location,
        integrations: &Arc<Integrations>,
    ) -> Arc<crate::identity::IdentityService> {
        if let Some(service) = location.identities.read().clone() {
            return service;
        }
        let service = crate::identity::IdentityService::new(integrations.store().clone());
        *location.identities.write() = Some(service.clone());
        service
    }

    /// One discovery load (`LiteLLMPlugin.load`).
    async fn load(&self, location: &Location, interval: Duration, force: bool) -> Loaded {
        let Some(integrations) = location.integrations.read().clone() else {
            return Loaded {
                connection: None,
                value: None,
            };
        };
        let entries = location.entries.read().clone();
        let configured = read_configured(&entries);
        let flag_on = oc_config::flag::enabled(&entries, "identities");
        let connection = integrations
            .active(oc_ai::catalog::litellm::INTEGRATION_ID)
            .await
            .ok()
            .flatten();
        // A provider that names an identity sends that identity's token
        // instead, as chat does (litellm.ts load).
        let named = if flag_on {
            configured.identity.clone()
        } else {
            None
        };
        let identity_token = match &named {
            Some(named) => {
                let service = self.identity_service(location, &integrations);
                match service.token(&entries, true, named).await {
                    Ok(token) => Some(token),
                    Err(_) => {
                        return Loaded {
                            connection: connection.as_ref().map(|c| c.key()),
                            value: None,
                        };
                    }
                }
            }
            None => None,
        };
        let resolved = if named.is_some() {
            Ok(None)
        } else {
            match &connection {
                Some(c) => integrations.resolve(c).await,
                None => Ok(None),
            }
        };
        let refused = match &resolved {
            Err(error)
                if error
                    .to_string()
                    .starts_with(oc_ai::credentials::flows::litellm::RENEWAL_REFUSED_PREFIX) =>
            {
                Some(error.to_string())
            }
            _ => None,
        };
        if named.is_none()
            && let Some(connection) = &connection
        {
            let status = refused.as_ref().map(|message| {
                oc_ai::credentials::integration::ConnectionStatus::needs_auth(message.clone(), None)
            });
            integrations.set_status(oc_ai::catalog::litellm::INTEGRATION_ID, connection, status);
        }
        if resolved.is_err() {
            // Its requests will fail too, so the list stays as it was.
            return Loaded {
                connection: connection.as_ref().map(|c| c.key()),
                value: None,
            };
        }
        // Chat also fills `{identity:<id>}` in header values with that identity's token.
        let request_headers = configured.headers.clone();
        let headers = if flag_on {
            let service = self.identity_service(location, &integrations);
            match service
                .headers(&entries, true, Some(&request_headers))
                .await
            {
                Ok(headers) => headers.unwrap_or_else(|| request_headers.clone()),
                Err(_) => {
                    return Loaded {
                        connection: connection.as_ref().map(|c| c.key()),
                        value: None,
                    };
                }
            }
        } else {
            request_headers.clone()
        };
        let credential = resolved.ok().flatten();
        let root = oc_ai::credentials::flows::litellm::resolve_root(
            configured.settings_base_url.as_deref(),
        )
        .or_else(|| {
            credential
                .as_ref()
                .and_then(|value| value.metadata())
                .and_then(|metadata| metadata.get("baseURL"))
                .and_then(Value::as_str)
                .and_then(|v| oc_ai::credentials::flows::litellm::resolve_root(Some(v)))
        })
        .or_else(oc_ai::credentials::flows::litellm::env_root);
        let Some(root) = root else {
            return Loaded {
                connection: connection.as_ref().map(|c| c.key()),
                value: Some(None),
            };
        };
        let api_key = identity_token.or_else(|| match &credential {
            Some(CredentialValue::Key { key, .. }) => Some(key.clone()),
            Some(CredentialValue::Oauth { access, .. }) => Some(access.clone()),
            _ => configured.request_api_key(),
        });
        // A sign-in's or identity's token changes on every renewal, but the user it names stays the same.
        let secret = match &named {
            Some(named) => format!("identity:{named}"),
            None => match &credential {
                Some(CredentialValue::Oauth { .. }) => "sign-in".to_string(),
                _ => crate::shared_cache::fingerprint(api_key.as_deref().unwrap_or("")),
            },
        };
        let connection_key = connection.as_ref().map(|c| c.key());
        let key = format!(
            "litellm:{}:{secret}:{}:{root}",
            connection_key.as_deref().unwrap_or("settings"),
            crate::shared_cache::fingerprint(&headers_json(&request_headers)),
        );
        let previous = location
            .state
            .read()
            .clone()
            .filter(|loaded| loaded.cache_key == key);
        let fetched = self
            .cache
            .get(&key, interval, force, {
                let http = self.http.clone();
                let root = root.clone();
                let api_key = api_key.clone();
                let headers = headers.clone();
                let user_agent = self.user_agent.clone();
                move || {
                    let http = http.clone();
                    let root = root.clone();
                    let api_key = api_key.clone();
                    let headers = headers.clone();
                    let user_agent = user_agent.clone();
                    async move {
                        discovery::fetch_models(
                            &http,
                            &root,
                            api_key.as_deref(),
                            &headers,
                            &user_agent,
                        )
                        .await
                    }
                }
            })
            .await;
        let models = match fetched {
            Ok(models) => models,
            Err(_) => match previous {
                Some(previous) => {
                    return Loaded {
                        connection: connection_key,
                        value: Some(Some(previous)),
                    };
                }
                None => {
                    return Loaded {
                        connection: connection_key,
                        value: None,
                    };
                }
            },
        };
        Loaded {
            connection: connection_key,
            value: Some(Some(LoadedState {
                cache_key: key,
                state: State {
                    base_url: format!("{root}/v1"),
                    models,
                },
            })),
        }
    }

    /// Takes a loaded value unless its connection is no longer the active
    /// one or it equals the current state.
    async fn apply(&self, location: &Location, loaded: Loaded) -> bool {
        let _permit = location.applying.lock().await;
        let Some(integrations) = location.integrations.read().clone() else {
            return false;
        };
        let active = integrations
            .active(oc_ai::catalog::litellm::INTEGRATION_ID)
            .await
            .ok()
            .flatten()
            .map(|c| c.key());
        if loaded.connection != active {
            return false;
        }
        let Some(value) = loaded.value else {
            return false;
        };
        let mut current = location.state.write();
        if *current == value {
            return false;
        }
        *current = value;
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

    /// Loads and applies, reloading the providers when the state changed.
    async fn refresh(self: &Arc<Self>, location: &Arc<Location>, interval: Duration, force: bool) {
        let loaded = self.load(location, interval, force).await;
        if self.apply(location, loaded).await {
            self.reload(location);
        }
    }

    /// Every 10 minutes, a refresh unless a load already runs.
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
                let (Some(litellm), Some(location)) = (me.upgrade(), weak.upgrade()) else {
                    return;
                };
                let mut loading = location.loading.lock();
                if loading.as_ref().is_some_and(|task| !task.is_finished()) {
                    continue;
                }
                let target = location.clone();
                *loading = Some(tokio::spawn(async move {
                    litellm.refresh(&target, INTERVAL, false).await
                }));
            }
        }));
    }

    /// After an account switch, applies the cached list at once while a
    /// forced load runs alongside and is applied when it finishes.
    fn switched(self: &Arc<Self>, location: &Arc<Location>) {
        let litellm = self.clone();
        let target = location.clone();
        let task = tokio::spawn(async move {
            let forced = {
                let litellm = litellm.clone();
                let target = target.clone();
                tokio::spawn(async move { litellm.load(&target, INTERVAL, true).await })
            };
            litellm.refresh(&target, FOREVER, false).await;
            let _ = target.initialized.set(());
            if let Ok(fresh) = forced.await
                && litellm.apply(&target, fresh).await
            {
                litellm.reload(&target);
            }
        });
        if let Some(previous) = location.loading.lock().replace(task) {
            previous.abort();
        }
        self.start_timer(location);
    }

    /// `credential.switched` for `litellm` reloads every running location.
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
                            != Some(oc_ai::catalog::litellm::INTEGRATION_ID)
                    {
                        continue;
                    }
                    let Some(litellm) = me.upgrade() else { return };
                    let locations: Vec<Arc<Location>> =
                        litellm.locations.lock().values().cloned().collect();
                    for location in locations {
                        litellm.switched(&location);
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_config::schema::{Entry, Info};
    use serde_json::json;

    fn entry(identity: Option<&str>) -> Entry {
        let mut provider = json!({"settings": {"baseURL": "https://proxy.example.com"}});
        if let Some(id) = identity {
            provider["identity"] = json!(id);
        }
        let info: Info = serde_json::from_value(json!({
            "providers": { "litellm": provider }
        }))
        .unwrap();
        Entry::document(None, info)
    }

    #[test]
    fn configured_identity_is_the_last_named() {
        let entries = vec![entry(Some("first")), entry(None), entry(Some("second"))];
        assert_eq!(
            read_configured(&entries).identity.as_deref(),
            Some("second")
        );
        let entries = vec![entry(None)];
        assert_eq!(read_configured(&entries).identity, None);
    }
}
