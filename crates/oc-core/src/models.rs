//! Providers, credentials and model resolution (`core/provider.ts`, `credential.ts`,
//! `model-resolver.ts`, `session/runner/model.ts`) on top of oc-ai's catalog.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use oc_ai::catalog::{
    self, Access, Catalog, IntegrationMethod, ModelsDev, ModelsDevOptions, ResolvedModel,
};
use oc_ai::credentials::store::CredentialEvent;
use oc_ai::credentials::{CredentialStore, CredentialValue, Integrations, Method};
use oc_schema::types::ModelRef;
use oc_storage::Database;

use crate::bus::Bus;

mod catalog_build;
mod credentials;
mod integrations;

// ---------- credential table ----------

/// A credential event observer that runs before the store's operation continues (see [`DbCredentials::observe`]).
pub type CredentialObserver =
    Arc<dyn Fn(CredentialEvent) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// Runs before a credential operation that publishes changes its rows (see [`DbCredentials::prepare`]).
pub type CredentialPreparer =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

pub struct DbCredentials {
    db: Database,
    bus: Bus,
    observers: parking_lot::RwLock<Vec<CredentialObserver>>,
    preparers: parking_lot::RwLock<Vec<CredentialPreparer>>,
}

// ---------- models.dev cache in kv ----------

pub struct KvCatalogCache(pub Database);

// ---------- model service ----------

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("No model is available for session {0}")]
    NotSelected(String),
    #[error("Model unavailable: {0}/{1}")]
    Unavailable(String, String),
    #[error("{0}")]
    Resolve(String),
}

/// One location's integration registry (upstream `Integration` is a location node): methods and
/// OAuth implementations, including plugin-registered ones, attempts and statuses. Credentials are
/// global (one store shared by every instance).
/// Built catalog with its fingerprint and the models.dev generation it was built from.
/// (The snapshots themselves are not retained: the generation counter invalidates
/// just as precisely, without keeping a second full copy of the catalog resident.)
type CatalogCacheEntry = (u64, u64, Catalog);

struct LocationIntegrations {
    integrations: Arc<Integrations>,
    /// The provider plugins' OAuth implementations are registered once per instance.
    oauth: std::sync::Once,
    /// The last built catalog and the fingerprint of its inputs (upstream keeps the `Provider` and
    /// `Model` states and rebuilds them only when they are invalidated).
    catalog: parking_lot::Mutex<Option<CatalogCacheEntry>>,
    /// Serializes catalog builds of the location: concurrent requests wait for the build in flight
    /// and reuse its result instead of building their own copy.
    building: tokio::sync::Mutex<()>,
    /// The config entries of the last catalog build, for per-request identity
    /// resolution (`ModelResolver.prepare` reads config on every resolve).
    entries: parking_lot::RwLock<Vec<oc_config::schema::Entry>>,
    /// Identity sign-in methods registered by the last build
    /// (`(provider integration, method id)`), for stale cleanup on rebuild.
    identity_methods: parking_lot::Mutex<Vec<(String, String)>>,
    /// Catalog builds of the location (for tests: a cached catalog is not rebuilt).
    builds: std::sync::atomic::AtomicU64,
    /// The OpenAI provider plugins' loaded state: the `openai` active connection's key and how it
    /// signs in. Reloaded when the active connection changes (upstream: on `credential.switched`).
    openai: parking_lot::Mutex<Option<(Option<String>, catalog::openai::SignIn)>>,
    /// The available providers the location's Provider State last announced, with the catalog build they were
    /// computed from (`provider.ts` `published`).
    announced: parking_lot::Mutex<Option<(usize, Vec<String>)>>,
}

impl LocationIntegrations {
    fn new(integrations: Arc<Integrations>) -> Arc<Self> {
        Arc::new(LocationIntegrations {
            integrations,
            oauth: std::sync::Once::new(),
            catalog: parking_lot::Mutex::new(None),
            building: tokio::sync::Mutex::new(()),
            entries: parking_lot::RwLock::new(Vec::new()),
            identity_methods: parking_lot::Mutex::new(Vec::new()),
            builds: std::sync::atomic::AtomicU64::new(0),
            openai: parking_lot::Mutex::new(None),
            announced: parking_lot::Mutex::new(None),
        })
    }
}

/// Hands the pages freed by a catalog build back to the OS. A build allocates several copies of
/// the models.dev catalog (plugin transforms cross the sidecar as JSON) and glibc keeps freed
/// pages of its arenas, so without this a long-lived server keeps the peak of its builds resident.
fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let trim = || {
            // SAFETY: `malloc_trim` only releases free memory of the allocator's own arenas.
            unsafe { libc::malloc_trim(0) };
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => drop(handle.spawn_blocking(trim)),
            Err(_) => trim(),
        }
    }
}

/// A `Hasher` fed through `io::Write` (fingerprints JSON without building the text).
struct HashWriter<'a>(&'a mut std::collections::hash_map::DefaultHasher);

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::hash::Hasher::write(self.0, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Models {
    /// The registry of catalogs built without a location (CLI listings, tests).
    pub integrations: Arc<Integrations>,
    default_location: Arc<LocationIntegrations>,
    by_location: parking_lot::Mutex<HashMap<String, Arc<LocationIntegrations>>>,
    store: Arc<dyn CredentialStore>,
    /// The same store, for its observers.
    credentials: Arc<DbCredentials>,
    pub models_dev: Arc<ModelsDev>,
    db: Database,
    user_agent: String,
    /// Server plugins (`provider`/`model` transforms between the internal provider plugins and the
    /// configured-provider plugin).
    plugins: parking_lot::RwLock<Option<Arc<crate::plugins::Plugins>>>,
    /// The ChatGPT plugin moved token-sharing credentials saved under `chatgpt-browser`.
    chatgpt_migrated: tokio::sync::OnceCell<()>,
    /// Root of the cross-process OAuth refresh locks (`<state>/locks`), given to every integration registry.
    lock_root: parking_lot::Mutex<Option<std::path::PathBuf>>,
    /// Company identity token resolution (2.5.1), over the same credential store.
    identities: Arc<crate::identity::IdentityService>,
}

/// Plugin storage of `opencode.provider.chatgpt` (`PluginHost.storage`: `plugin:<utf-16 hex id>:<key>` in kv).
struct PluginKv {
    db: Database,
    namespace: String,
}

impl PluginKv {
    fn new(db: Database, plugin: &str) -> Self {
        let hex: String = plugin.encode_utf16().map(|u| format!("{u:04x}")).collect();
        PluginKv {
            db,
            namespace: format!("plugin:{hex}:"),
        }
    }
}

#[async_trait]
impl oc_ai::credentials::KvStore for PluginKv {
    async fn get(&self, key: &str) -> anyhow::Result<Option<Value>> {
        self.db.kv_get(&format!("{}{key}", self.namespace))
    }
    async fn set(&self, key: &str, value: Value) -> anyhow::Result<()> {
        self.db.kv_set(&format!("{}{key}", self.namespace), &value)
    }
    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        self.db.kv_remove(&format!("{}{key}", self.namespace))
    }
}

fn method(m: &IntegrationMethod) -> Method {
    match m {
        IntegrationMethod::Key { label } => Method::Key {
            label: label.clone(),
            form: None,
        },
        IntegrationMethod::Env { names } => Method::Env {
            names: names.clone(),
        },
    }
}

impl Models {
    pub fn new(db: Database, bus: Bus, channel: &str, version: &str) -> Models {
        let credentials = DbCredentials::new(db.clone(), bus);
        let store: Arc<dyn CredentialStore> = credentials.clone();
        let ua = oc_ai::credentials::user_agent(channel, version, "opencode");
        let integrations = Integrations::new(store.clone());
        let identities = crate::identity::IdentityService::new(store.clone());
        Models {
            integrations: integrations.clone(),
            default_location: LocationIntegrations::new(integrations),
            by_location: parking_lot::Mutex::new(HashMap::new()),
            store,
            credentials,
            models_dev: Arc::new(ModelsDev::with_reqwest(
                ModelsDevOptions::from_env(ua.clone()),
                Arc::new(KvCatalogCache(db.clone())),
            )),
            db,
            user_agent: ua,
            plugins: parking_lot::RwLock::new(None),
            chatgpt_migrated: tokio::sync::OnceCell::new(),
            lock_root: parking_lot::Mutex::new(None),
            identities,
        }
    }

    /// Runs `observer` after every credential event, before the credential operation continues
    /// ([`DbCredentials::observe`]).
    pub fn observe_credentials(&self, observer: CredentialObserver) {
        self.credentials.observe(observer);
    }

    /// The credential store (`Credential.Service`): writes through it publish the credential events.
    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        self.credentials.clone()
    }

    /// Runs `preparer` before a credential operation changes the stored rows ([`DbCredentials::prepare`]).
    pub fn prepare_credentials(&self, preparer: CredentialPreparer) {
        self.credentials.prepare(preparer);
    }

    /// The Provider State's first notify at location `key` (it always announces): whether this is it.
    pub fn first_notify(&self, key: &str) -> bool {
        let state = self.location_integrations(key);
        let mut announced = state.announced.lock();
        if announced.is_some() {
            return false;
        }
        // No catalog build has id 0: the next comparison uses what the location's catalog was built with.
        *announced = Some((0, Vec::new()));
        true
    }

    /// Records the providers location `key` announces with `catalog` (built with the current connections), unless
    /// it already recorded what this build announces.
    pub fn note_availability(&self, key: &str, catalog: &Catalog) {
        let state = self.location_integrations(key);
        let mut announced = state.announced.lock();
        if announced
            .as_ref()
            .is_none_or(|(build, _)| *build != catalog.build_id())
        {
            *announced = Some((catalog.build_id(), catalog.available_ids().to_vec()));
        }
    }

    /// The Provider State's notify after a credential or integration change (`provider.ts`): whether the providers
    /// available at location `key` differ from the ones it last announced. The location's provider records (its
    /// latest catalog) are filtered again by the integrations' current connections; a change that leaves the same
    /// providers available is not a catalog change. A location whose catalog was never built has announced
    /// nothing to compare with (a credential change first builds every loaded location's catalog, see
    /// [`Models::note_availability`]).
    pub async fn availability_changed(&self, key: &str) -> bool {
        let Some(catalog) = self.plugins.read().as_ref().and_then(|p| p.catalog(key)) else {
            return false;
        };
        let Some(state) = self.by_location.lock().get(key).cloned() else {
            return false;
        };
        let Ok(list) = state.integrations.list().await else {
            return false;
        };
        let mut access = Access::new();
        for info in list {
            access.set(
                info.id.clone(),
                info.connections.iter().map(|c| c.key()).collect(),
            );
        }
        let now = catalog.available_with(&access);
        let mut announced = state.announced.lock();
        let changed = match &*announced {
            Some((build, before)) if *build == catalog.build_id() => *before != now,
            // A rebuilt catalog announced what it was built with.
            _ => catalog.available_ids() != now.as_slice(),
        };
        *announced = Some((catalog.build_id(), now));
        changed
    }

    /// Coordinate OAuth refreshes with other processes through file locks under `root` (`Credential.lock`).
    pub fn set_lock_root(&self, root: std::path::PathBuf) {
        self.integrations.set_lock_root(Some(root.clone()));
        for state in self.by_location.lock().values() {
            state.integrations.set_lock_root(Some(root.clone()));
        }
        *self.lock_root.lock() = Some(root);
    }

    /// The active connection's credential for `provider_id`, resolved through location `key`'s
    /// integration registry (its env methods and OAuth refresh implementations).
    pub async fn credential(
        &self,
        key: Option<&str>,
        catalog: &Catalog,
        provider_id: &str,
    ) -> Option<CredentialValue> {
        let integration = catalog
            .provider(provider_id)
            .and_then(|p| p.integration_id.clone())
            .unwrap_or_else(|| provider_id.to_string());
        let integrations = self.integrations_for(key);
        let connection = integrations.active(&integration).await.ok().flatten()?;
        integrations.resolve(&connection).await.ok().flatten()
    }

    /// Resolution dependencies for location `key` (upstream `ModelResolver` is a location node):
    /// `aisdk:` packages run through the AI SDK bridge in the plugin sidecar.
    pub fn resolve_options(&self, key: Option<&str>) -> catalog::resolve::ResolveOptions {
        let mut options = catalog::resolve::ResolveOptions::default();
        if let (Some(plugins), Some(key)) = (self.plugins.read().clone(), key) {
            let claude = plugins.claude.clone();
            let inner: Arc<dyn oc_ai::aisdk::AiSdkBridge> =
                Arc::new(crate::aisdk::LocationBridge::new(plugins, key));
            // The Claude Agent provider's language model is served natively in front of the sidecar.
            options.aisdk = Some(Arc::new(crate::claude_agent::bridge::ClaudeBridge {
                inner,
                claude,
                key: key.to_string(),
            }));
        }
        options
    }

    /// `ModelResolver.resolveModel`: [`Catalog::resolve_with`] plus the AI SDK package load.
    pub async fn resolve_model(
        &self,
        key: Option<&str>,
        catalog: &Catalog,
        provider_id: &str,
        model_id: &str,
        variant: Option<&str>,
        credential: Option<&CredentialValue>,
    ) -> Result<ResolvedModel, catalog::resolve::ResolveError> {
        let mut options = self.resolve_options(key);
        // A provider that names an identity sends its current token on every
        // resolve (2.5.1 `ModelResolver.prepare`); no fallback to its own key.
        if let Some(named) = catalog
            .provider(provider_id)
            .and_then(|p| p.experimental.as_ref())
            .and_then(|e| e.identity.clone())
        {
            let state = match key {
                Some(k) => self.location_integrations(k),
                None => self.default_location.clone(),
            };
            let entries = state.entries.read().clone();
            let flag_on = oc_config::flag::enabled(&entries, "identities");
            let token = self
                .identities
                .token(&entries, flag_on, &named)
                .await
                .map_err(|e| catalog::resolve::ResolveError::Identity {
                    detail: e.to_string(),
                })?;
            let selected_headers = catalog
                .model(provider_id, model_id)
                .and_then(|model| catalog::resolve::with_variant(model, variant).ok())
                .and_then(|m| m.headers);
            let carries_named = selected_headers
                .as_ref()
                .is_some_and(|h| crate::identity::referenced(Some(h)).contains(&named));
            let headers = match &selected_headers {
                Some(headers) => Some(
                    self.identities
                        .headers(&entries, flag_on, Some(headers))
                        .await
                        .map_err(|e| catalog::resolve::ResolveError::Identity {
                            detail: e.to_string(),
                        })?
                        .unwrap_or_default(),
                ),
                None => None,
            };
            options.identity = Some(catalog::resolve::IdentityAuth {
                named,
                token,
                headers,
                carries_named,
            });
        }
        let resolved =
            catalog.resolve_with(provider_id, model_id, variant, credential, &options)?;
        resolved.initialize().await?;
        Ok(resolved)
    }

    /// `SessionRunnerModel.resolve`: session model → config model → first available text model, then the
    /// `experimental.model.resolve` hook for the request (`kind`, `agent`).
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_for_session(
        &self,
        key: Option<&str>,
        catalog: &Catalog,
        session_id: &str,
        session_model: Option<&ModelRef>,
        config_model: Option<&ModelRef>,
        kind: crate::plugin_request::Kind,
        agent: &str,
    ) -> anyhow::Result<ResolvedModel> {
        // Without a session model, `ModelResolver.resolve()` takes `Model.default`: the configured model only when
        // the catalog has it enabled (with a package), else the first available text model. A configured model that
        // is missing (a stale config, a provider's model that went away) falls back instead of failing the step.
        let configured = config_model.filter(|c| {
            catalog
                .model(&c.provider_id, &c.id)
                .is_some_and(|m| m.enabled && m.has_package())
        });
        let pick = session_model.or(configured).cloned().or_else(|| {
            catalog.select(None).map(|m| ModelRef {
                id: m.id.clone(),
                provider_id: m.provider_id.clone(),
                variant: None,
            })
        });
        let Some(r) = pick else {
            return Err(ModelError::NotSelected(session_id.into()).into());
        };
        if catalog.model(&r.provider_id, &r.id).is_none() {
            return Err(ModelError::Unavailable(r.provider_id.clone(), r.id.clone()).into());
        }
        self.resolve_selected(key, catalog, session_id, &r, kind, agent)
            .await
    }

    /// The selected model `r` through the `experimental.model.resolve` hook. A hook may switch to another model of
    /// the same provider, including models hidden from the picker; the credentials stay the selection's. Another
    /// provider's model is unavailable.
    pub async fn resolve_selected(
        &self,
        key: Option<&str>,
        catalog: &Catalog,
        session_id: &str,
        selected: &ModelRef,
        kind: crate::plugin_request::Kind,
        agent: &str,
    ) -> anyhow::Result<ResolvedModel> {
        let plugins = self.plugins.read().clone();
        let r = match (plugins, key) {
            (Some(plugins), Some(key)) => crate::plugin_request::resolve_model(
                &plugins, key, session_id, agent, kind, selected,
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?,
            _ => selected.clone(),
        };
        let r = &r;
        if r != selected
            && (r.provider_id != selected.provider_id
                || catalog.model(&r.provider_id, &r.id).is_none())
        {
            return Err(ModelError::Unavailable(r.provider_id.clone(), r.id.clone()).into());
        }
        let credential = self.credential(key, catalog, &r.provider_id).await;
        // The requested variant stays in the resolved ref (`"default"` included, as a switched session
        // model carries it); `withVariant` treats `"default"` as no overlay.
        self.resolve_model(
            key,
            catalog,
            &r.provider_id,
            &r.id,
            r.variant.as_deref(),
            credential.as_ref(),
        )
        .await
        .map_err(|e| ModelError::Resolve(e.to_string()).into())
    }
}
