//! Building and caching the model catalog for a location.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use oc_ai::catalog;
use oc_ai::catalog::{Access, Catalog, ConfigProviders};
use oc_ai::credentials::Integrations;
use oc_config::schema::Entry;
use serde_json::Value;

use super::{HashWriter, LocationIntegrations, Models, method, release_freed_memory};

impl Models {
    /// Build the location catalog (models.dev → data plugins → configured providers).
    pub async fn catalog(&self, entries: &[Entry]) -> anyhow::Result<Catalog> {
        self.catalog_at(entries, None).await
    }

    /// [`Models::catalog`] of the plugin location `key`: plugin `provider` and `model` transforms
    /// run after the internal provider plugins, before the configured-provider plugin.
    pub async fn catalog_at(
        &self,
        entries: &[Entry],
        key: Option<&str>,
    ) -> anyhow::Result<Catalog> {
        let catalog = self.build_catalog_at(entries, key).await?;
        // Built-in session hooks look up the request's model in the location's catalog.
        if let (Some(plugins), Some(key)) = (self.plugins.read().clone(), key) {
            plugins.set_catalog(key, Some(catalog.clone()));
        }
        Ok(catalog)
    }

    pub(super) async fn build_catalog_at(
        &self,
        entries: &[Entry],
        key: Option<&str>,
    ) -> anyhow::Result<Catalog> {
        // OpenCode 2.4.6 applies each model's recommended API unconditionally (it removed the
        // `recommended_api` flag), so the canonical catalog is already the recommended one.
        // Speed tiers stay off: 2.4.6 removed `Model.Speed` and lists them as ordinary entries.
        let snapshots = self
            .models_dev
            .get_with_options(true, false)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let (sections, integration_documents, default_model) = config_documents(entries);
        let mut fingerprint = DefaultHasher::new();
        hash_config_documents(
            &mut fingerprint,
            &sections,
            &integration_documents,
            &default_model,
        );
        let config = ConfigProviders::from_documents(&sections)
            .with_default_model(default_model)
            .with_identities_enabled(oc_config::flag::enabled(entries, "identities"));
        // Plugin order (core/src/plugin/internal.ts): models.dev, then the provider and web-search plugins, then
        // the configured-provider plugin.
        let dev_specs = catalog::models_dev::integrations(&snapshots);
        let state = match key {
            Some(k) => self.location_integrations(k),
            None => self.default_location.clone(),
        };
        *state.entries.write() = entries.to_vec();
        // One build at a time per location; requests that waited find the result below.
        let _building = state.building.lock().await;
        // Taken before any plugin transform runs: a change during the build makes the next request
        // rebuild.
        let host = self.plugins.read().clone();
        let plugin_state = match (&host, key) {
            (Some(plugins), Some(key)) => Some(plugins.catalog_state(key)),
            _ => None,
        };
        let integrations = &state.integrations;
        register_specs(integrations, &dev_specs);
        self.register_builtin_integrations(&state, &snapshots, &sections, entries);
        let (claude, local) = start_location_provider_plugins(&host, key, integrations).await;
        // Plugin `integration` transforms run between the internal plugins and the configured ones.
        if let (Some(host), Some(key)) = (&host, key) {
            host.integrations(key, integrations).await;
        }
        let known: HashSet<String> = integrations.refs().into_iter().map(|r| r.id).collect();
        register_specs(integrations, &config.integrations(|id| known.contains(id)));
        let access = integration_access(integrations, &mut fingerprint).await?;
        let configured: HashSet<String> = integrations.refs().into_iter().map(|r| r.id).collect();
        // The OpenAI provider plugins (openai.ts, chatgpt.ts, openai-context-caps.ts) and their loaded
        // sign-in state.
        let builtin = |id: &str| match (&host, key) {
            (Some(plugins), Some(key)) => plugins.builtin_enabled(key, id),
            _ => true,
        };
        // opencode.config.policy (a `post` plugin): denied providers are removed after every other transform.
        let policies = if builtin(crate::policy::PLUGIN_ID) {
            crate::policy::statements(entries)
        } else {
            vec![]
        };
        // `integration.use` names the account behind each integration's active stored credential; a change of
        // account rebuilds the catalog. Reading stored metadata never refreshes a credential.
        let accounts = if policies.is_empty() {
            crate::policy::Accounts::new()
        } else {
            crate::policy::accounts(&integrations.store().all().await.unwrap_or_default())
        };
        let suppliers = oc_config::integration::suppliers(entries);
        let (chatgpt_on, openai_on, caps_on) = (
            builtin(catalog::openai::CHATGPT_PLUGIN_ID),
            builtin(catalog::openai::OPENAI_PLUGIN_ID),
            builtin(catalog::openai::CONTEXT_CAPS_PLUGIN_ID),
        );
        if chatgpt_on {
            self.migrate_chatgpt_credentials().await;
        }
        let sign_in = self.openai_sign_in(state.as_ref()).await;
        if let (Some(plugins), Some(key)) = (&host, key) {
            plugins.openai.set(key, sign_in.clone());
        }
        let connected = std::env::var("OPENCODE_API_KEY").is_ok_and(|v| !v.is_empty())
            || access
                .connections("opencode")
                .is_some_and(|c| !c.is_empty());
        let (logins, copilot_login) = credential_logins(integrations).await;
        let inputs = PluginInputs {
            snapshots,
            sections,
            integration_documents,
            config,
            configured,
            logins,
            sign_in,
            copilot_login,
            local,
            connected,
            claude,
            policies,
            accounts,
            suppliers,
            chatgpt_on,
            openai_on,
            caps_on,
            litellm_on: builtin(crate::provider_plugins::litellm::PLUGIN_ID)
                && oc_config::flag::enabled(entries, "litellm"),
        };
        inputs.hash_into(&mut fingerprint, plugin_state);
        // The Copilot plugin's loaded state is an input too: its revision when the cached catalog
        // was built (the initial `/models` load and every reload after a credential switch change it).
        let copilot = match (&host, key) {
            (Some(plugins), Some(key)) => plugins.copilot_enabled(key),
            _ => false,
        };
        let current_revision = host
            .as_ref()
            .map(|host| copilot_revision(copilot, host))
            .unwrap_or(0);
        let litellm_on = inputs.litellm_on;
        let slot = CatalogSlot {
            state: state.as_ref(),
            fingerprint,
            copilot,
            litellm: litellm_on,
            generation: self.models_dev.generation(),
        };
        let current_litellm_revision = host
            .as_ref()
            .map(|host| litellm_revision(litellm_on, host))
            .unwrap_or(0);
        if let Some(catalog) = slot.cached(slot.key(current_revision, current_litellm_revision)) {
            return Ok(catalog);
        }
        let (Some(plugins_host), Some(key)) = (host, key) else {
            let mut plugins = inputs.plugins(Some(catalog::copilot::State::default()), None);
            let post = plugins.len() - 2;
            return slot.store(
                (0, 0),
                Catalog::build_staged(
                    &mut plugins,
                    post,
                    &access,
                    async |r| r,
                    async |m, d, r| (m, d, r),
                )
                .await,
            );
        };
        build_location_catalog(&slot, &inputs, &access, plugins_host, key, integrations).await
    }
}

/// The config documents' `providers` sections, the integration documents' providers and the configured default
/// model.
fn config_documents(
    entries: &[Entry],
) -> (
    Vec<Value>,
    Vec<catalog::config::IntegrationDocument>,
    Option<catalog::config::ModelSelection>,
) {
    // Integration documents are left out: their providers authenticate with the integration's connection, so they
    // add no integration or method, and the integration's own plugin applies them earlier in the provider chain.
    let sections: Vec<Value> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Document {
                info,
                integration: None,
                ..
            } => info
                .providers
                .as_ref()
                .map(|p| serde_json::to_value(p).unwrap_or(Value::Null)),
            _ => None,
        })
        .collect();
    let integration_documents: Vec<catalog::config::IntegrationDocument> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Document {
                info,
                integration: Some(source),
                ..
            } => Some(catalog::config::IntegrationDocument {
                integration_id: source.integration_id.clone(),
                connection: source.connection_key()?,
                providers: info
                    .providers
                    .as_ref()
                    .map(|p| {
                        catalog::config::parse_providers(
                            &serde_json::to_value(p).unwrap_or(Value::Null),
                        )
                    })
                    .unwrap_or_default(),
            }),
            _ => None,
        })
        .collect();
    // The configured top-level `model` is the catalog default (core/src/config/plugin/provider.ts).
    let default_model = oc_config::fold::model(entries).map(|m| catalog::config::ModelSelection {
        provider_id: m.provider_id.clone(),
        model: m.model.clone(),
        variant: m.variant.clone(),
    });
    (sections, integration_documents, default_model)
}

fn hash_config_documents(
    fingerprint: &mut DefaultHasher,
    sections: &[Value],
    integration_documents: &[catalog::config::IntegrationDocument],
    default_model: &Option<catalog::config::ModelSelection>,
) {
    use std::hash::Hash;
    for section in sections {
        let _ = serde_json::to_writer(HashWriter(&mut *fingerprint), section);
        0u8.hash(fingerprint);
    }
    format!("{integration_documents:?}").hash(fingerprint);
    format!("{default_model:?}").hash(fingerprint);
}

/// Starts the location's claude-agent plugin and lists the providers its local model servers serve, removing the
/// integration of each one discovered without the integration's connection.
async fn start_location_provider_plugins(
    host: &Option<Arc<crate::plugins::Plugins>>,
    key: Option<&str>,
    integrations: &Arc<Integrations>,
) -> (
    Option<crate::claude_agent::ProviderPlugin>,
    Vec<catalog::local::Discovered>,
) {
    // opencode.provider.claude-agent: its integration, saved catalog and login check start with the location.
    let claude = match (host, key) {
        (Some(plugins), Some(key))
            if plugins.builtin_enabled(key, crate::claude_agent::PLUGIN_ID) =>
        {
            plugins.claude.activate(key, integrations).await;
            plugins.claude.provider_plugin(key)
        }
        _ => None,
    };
    // opencode.provider.{lmstudio,ollama,vllm}: a provider discovered on a local server needs no integration
    // (each plugin's integration transform removes it while its inventory is not empty), unless the discovery
    // used the integration's connection: a key connection lives on the integration.
    let local: Vec<catalog::local::Discovered> = match (host, key) {
        (Some(plugins), Some(key)) => plugins
            .local
            .discovered(key)
            .into_iter()
            .filter(|d| plugins.builtin_enabled(key, d.kind.plugin_id()))
            .collect(),
        _ => vec![],
    };
    for discovered in local.iter().filter(|d| !d.connected) {
        integrations.remove(discovered.kind.provider_id());
    }
    (claude, local)
}

/// The provider plugins' login settings and the Copilot login's base URL, from the integrations' stored
/// credentials.
async fn credential_logins(
    integrations: &Integrations,
) -> (catalog::transforms::CredentialLogins, Option<String>) {
    // The provider plugins' login settings, from each integration's stored credential (a credential update
    // or switch that changes them rebuilds the catalog).
    let mut logins = catalog::transforms::CredentialLogins::default();
    for id in catalog::transforms::LOGIN_INTEGRATIONS {
        logins.set(id, integrations.stored(id).await.as_ref());
    }
    let copilot_login = catalog::copilot::GithubCopilot::login_base_url(
        integrations
            .stored(catalog::copilot::PROVIDER_ID)
            .await
            .as_ref(),
    );
    (logins, copilot_login)
}

/// Names the integrations in `specs` and registers their sign-in methods.
fn register_specs(integrations: &Integrations, specs: &[catalog::IntegrationSpec]) {
    for spec in specs {
        if let Some(name) = &spec.name {
            integrations.update(&spec.id, |r| r.name = name.clone());
        }
        for m in &spec.methods {
            integrations.register_method(&spec.id, method(m));
        }
    }
}

/// Each integration's connection keys, also hashed into the fingerprint.
async fn integration_access(
    integrations: &Integrations,
    fingerprint: &mut DefaultHasher,
) -> anyhow::Result<Access> {
    let mut access = Access::new();
    for info in integrations
        .list()
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
    {
        let keys: Vec<String> = info.connections.iter().map(|c| c.key()).collect();
        {
            use std::hash::Hash;
            info.id.hash(fingerprint);
            keys.hash(fingerprint);
        }
        access.set(info.id.clone(), keys);
    }
    Ok(access)
}

fn copilot_revision(copilot: bool, host: &Arc<crate::plugins::Plugins>) -> u64 {
    if copilot { host.copilot.revision() } else { 0 }
}

fn litellm_revision(litellm: bool, host: &Arc<crate::plugins::Plugins>) -> u64 {
    if litellm { host.litellm.revision() } else { 0 }
}

/// Everything the catalog plugins of one build are made from.
struct PluginInputs {
    snapshots: Arc<Vec<catalog::models_dev::Snapshot>>,
    sections: Vec<Value>,
    integration_documents: Vec<catalog::config::IntegrationDocument>,
    config: ConfigProviders,
    configured: HashSet<String>,
    logins: catalog::transforms::CredentialLogins,
    sign_in: catalog::openai::SignIn,
    copilot_login: Option<String>,
    local: Vec<catalog::local::Discovered>,
    connected: bool,
    claude: Option<crate::claude_agent::ProviderPlugin>,
    policies: Vec<oc_config::policy::Statement>,
    accounts: crate::policy::Accounts,
    suppliers: HashMap<String, String>,
    chatgpt_on: bool,
    openai_on: bool,
    caps_on: bool,
    litellm_on: bool,
}

impl PluginInputs {
    /// Hashes the inputs (with the plugin host's catalog state) into the catalog fingerprint.
    fn hash_into(&self, fingerprint: &mut DefaultHasher, plugin_state: Option<u64>) {
        use std::hash::Hash;
        let mut ids: Vec<&String> = self.configured.iter().collect();
        ids.sort();
        ids.hash(fingerprint);
        self.connected.hash(fingerprint);
        self.logins.hash(fingerprint);
        self.copilot_login.hash(fingerprint);
        plugin_state.hash(fingerprint);
        serde_json::to_string(&self.claude.as_ref().map(|c| &c.catalog))
            .unwrap_or_default()
            .hash(fingerprint);
        (
            &self.sign_in,
            self.chatgpt_on,
            self.openai_on,
            self.caps_on,
            self.litellm_on,
        )
            .hash(fingerprint);
        serde_json::to_string(&self.policies)
            .unwrap_or_default()
            .hash(fingerprint);
        self.accounts.hash(fingerprint);
        format!("{:?}", self.local).hash(fingerprint);
        let mut supplied: Vec<(&String, &String)> = self.suppliers.iter().collect();
        supplied.sort();
        supplied.hash(fingerprint);
    }

    /// The catalog plugins in upstream order, with the Copilot plugin's loaded state when it is enabled.
    fn plugins(
        &self,
        copilot: Option<catalog::copilot::State>,
        litellm: Option<catalog::litellm::State>,
    ) -> Vec<Box<dyn catalog::CatalogPlugin + Send>> {
        // Upstream registers the OpenCode Zen provider plugin among the provider plugins, before the
        // configured-provider plugin (core/src/plugin/internal.ts `pre`/`post`).
        let mut plugins: Vec<Box<dyn catalog::CatalogPlugin + Send>> = vec![
            Box::new(catalog::ModelsDevPlugin::new(self.snapshots.clone())),
            Box::new(catalog::DataPlugins::new(self.configured.clone())),
            Box::new(catalog::transforms::ProviderTransforms {
                env: catalog::transforms::process_env(),
                logins: self.logins.clone(),
            }),
        ];
        // opencode.provider.chatgpt (token sharing), ahead of the other provider plugins.
        if self.chatgpt_on {
            plugins.push(Box::new(catalog::openai::ChatGpt {
                sign_in: self.sign_in.clone(),
                sections: self.sections.clone(),
                plan: catalog::models_dev::Snapshot::subscription(
                    &self.snapshots,
                    catalog::openai::CHATGPT_LIST,
                ),
            }));
        }
        // opencode.provider.github.copilot (github-copilot.ts:216-244) with the location's loaded state.
        if let Some(state) = copilot {
            plugins.push(Box::new(catalog::copilot::GithubCopilot {
                state,
                login: self.copilot_login.clone(),
            }));
        }
        // opencode.provider.litellm (litellm.ts transform), after Copilot.
        if let Some(state) = litellm {
            plugins.push(Box::new(catalog::litellm::LiteLLM { state }));
        }
        // opencode.provider.google-ai-plan (google-ai-plan.ts transform).
        plugins.push(Box::new(catalog::google_ai_plan::GoogleAIPlan));
        // opencode.provider.lmstudio and opencode.provider.ollama (before the OpenCode plugin).
        let (early, late): (Vec<_>, Vec<_>) = self
            .local
            .iter()
            .cloned()
            .partition(|d| d.kind != catalog::local::Kind::Vllm);
        plugins.push(Box::new(catalog::local::LocalProviders {
            providers: early,
        }));
        // opencode.provider.opencode: the Console document's providers (`integrate`), then the keyless provider.
        plugins.push(Box::new(catalog::config::IntegrationProviders {
            documents: self.integration_documents.clone(),
        }));
        plugins.push(Box::new(catalog::plugins::OpencodeZen {
            connected: self.connected,
        }));
        // Responses WebSocket transport defaults of the openai/azure/xai provider plugins.
        plugins.push(Box::new(catalog::plugins::ResponsesWebSockets));
        // opencode.provider.openai (Codex) and opencode.provider.openai-context-caps.
        if self.openai_on {
            plugins.push(Box::new(catalog::openai::OpenAi {
                sign_in: self.sign_in.clone(),
                sections: self.sections.clone(),
                plan: catalog::models_dev::Snapshot::subscription(
                    &self.snapshots,
                    catalog::openai::CODEX_LIST,
                ),
            }));
        }
        if self.caps_on {
            plugins.push(Box::new(catalog::openai::OpenAiContextCaps {
                sign_in: self.sign_in.clone(),
            }));
        }
        // opencode.provider.vllm.
        plugins.push(Box::new(catalog::local::LocalProviders { providers: late }));
        // opencode.provider.claude-agent, the last provider plugin.
        if let Some(claude) = &self.claude {
            plugins.push(Box::new(crate::claude_agent::ProviderPlugin {
                catalog: claude.catalog.clone(),
            }));
        }
        plugins.push(Box::new(self.config.clone()));
        plugins.push(Box::new(crate::policy::Providers {
            statements: self.policies.clone(),
            accounts: self.accounts.clone(),
            suppliers: self.suppliers.clone(),
        }));
        plugins
    }
}

/// A location's cached catalog and the fingerprint of the inputs a build is keyed by.
struct CatalogSlot<'s> {
    state: &'s LocationIntegrations,
    fingerprint: DefaultHasher,
    copilot: bool,
    litellm: bool,
    generation: u64,
}

impl CatalogSlot<'_> {
    /// The fingerprint finished with the Copilot plugin's state and revision.
    fn key(&self, copilot_revision: u64, litellm_revision: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut fingerprint = self.fingerprint.clone();
        self.copilot.hash(&mut fingerprint);
        copilot_revision.hash(&mut fingerprint);
        self.litellm.hash(&mut fingerprint);
        litellm_revision.hash(&mut fingerprint);
        fingerprint.finish()
    }

    /// The cached catalog, when it was built from the same inputs and models.dev generation.
    fn cached(&self, current: u64) -> Option<Catalog> {
        if let Some((built, built_gen, catalog)) = &*self.state.catalog.lock()
            && *built == current
            && *built_gen == self.generation
        {
            return Some(catalog.clone());
        }
        None
    }

    fn store(&self, revision: (u64, u64), catalog: Catalog) -> anyhow::Result<Catalog> {
        *self.state.catalog.lock() = Some((
            self.key(revision.0, revision.1),
            self.generation,
            catalog.clone(),
        ));
        self.state
            .builds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        release_freed_memory();
        Ok(catalog)
    }
}

/// Builds a plugin location's catalog through the plugin host's `provider` and `model` transforms; the first
/// build with the Copilot plugin enabled waits for its load and is redone when the load changed its state.
async fn build_location_catalog(
    slot: &CatalogSlot<'_>,
    inputs: &PluginInputs,
    access: &Access,
    plugins_host: Arc<crate::plugins::Plugins>,
    key: &str,
    integrations: &Arc<Integrations>,
) -> anyhow::Result<Catalog> {
    let copilot = slot.copilot;
    let litellm = slot.litellm;
    let key = key.to_string();
    let mut first = true;
    loop {
        let revision = (
            copilot_revision(copilot, &plugins_host),
            litellm_revision(litellm, &plugins_host),
        );
        let mut plugins = inputs.plugins(
            copilot.then(|| plugins_host.copilot.state(&key)),
            litellm.then(|| plugins_host.litellm.state(&key)),
        );
        let post = plugins.len() - 2;
        let (p1, k1, p2, k2) = (
            plugins_host.clone(),
            key.clone(),
            plugins_host.clone(),
            key.clone(),
        );
        let catalog = Catalog::build_staged(
            &mut plugins,
            post,
            access,
            async move |records| p1.provider_records(&k1, records).await,
            async move |models, default, records| {
                p2.model_records(&k2, models, default, records).await
            },
        )
        .await;
        if !(copilot || litellm) || !first {
            return slot.store(revision, catalog);
        }
        first = false;
        // The plugins load when the location first needs them (upstream: on
        // activation); the first build waits for those loads and is redone
        // when either changed the state.
        let mut changed = false;
        if copilot {
            let headers = catalog
                .provider(catalog::copilot::PROVIDER_ID)
                .and_then(|p| p.headers.clone());
            changed |= plugins_host
                .copilot
                .register(&key, integrations, headers)
                .await;
        }
        if litellm {
            changed |= plugins_host.litellm.register(&key, integrations).await;
        }
        if !changed {
            return slot.store(revision, catalog);
        }
    }
}
