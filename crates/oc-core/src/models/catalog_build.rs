//! Building and caching the model catalog for a location.

use std::collections::HashSet;
use std::sync::Arc;

use oc_ai::catalog;
use oc_ai::catalog::{Access, Catalog, ConfigProviders};
use oc_config::schema::Entry;
use serde_json::Value;

use super::{HashWriter, Models, method, release_freed_memory};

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
        let default_model =
            oc_config::fold::model(entries).map(|m| catalog::config::ModelSelection {
                provider_id: m.provider_id.clone(),
                model: m.model.clone(),
                variant: m.variant.clone(),
            });
        let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
        {
            use std::hash::Hash;
            for section in &sections {
                let _ = serde_json::to_writer(HashWriter(&mut fingerprint), section);
                0u8.hash(&mut fingerprint);
            }
            format!("{integration_documents:?}").hash(&mut fingerprint);
            format!("{default_model:?}").hash(&mut fingerprint);
        }
        let config = ConfigProviders::from_documents(&sections).with_default_model(default_model);
        // Plugin order (core/src/plugin/internal.ts): models.dev, then the provider and web-search plugins, then
        // the configured-provider plugin.
        let dev_specs = catalog::models_dev::integrations(&snapshots);
        let state = match key {
            Some(k) => self.location_integrations(k),
            None => self.default_location.clone(),
        };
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
        let register_specs = |specs: &[catalog::IntegrationSpec]| {
            for spec in specs {
                if let Some(name) = &spec.name {
                    integrations.update(&spec.id, |r| r.name = name.clone());
                }
                for m in &spec.methods {
                    integrations.register_method(&spec.id, method(m));
                }
            }
        };
        register_specs(&dev_specs);
        self.register_builtin_integrations(&state, &snapshots, &sections);
        // opencode.provider.claude-agent: its integration, saved catalog and login check start with the location.
        let claude = match (&host, key) {
            (Some(plugins), Some(key))
                if plugins.builtin_enabled(key, crate::claude_agent::PLUGIN_ID) =>
            {
                plugins.claude.activate(key, &state.integrations).await;
                plugins.claude.provider_plugin(key)
            }
            _ => None,
        };
        // opencode.provider.{lmstudio,ollama,vllm}: a provider discovered on a local server needs no integration
        // (each plugin's integration transform removes it while its inventory is not empty), unless the discovery
        // used the integration's connection: a key connection lives on the integration.
        let local: Vec<catalog::local::Discovered> = match (&host, key) {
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
        // Plugin `integration` transforms run between the internal plugins and the configured ones.
        if let (Some(host), Some(key)) = (&host, key) {
            host.integrations(key, integrations).await;
        }
        let known: HashSet<String> = integrations.refs().into_iter().map(|r| r.id).collect();
        register_specs(&config.integrations(|id| known.contains(id)));
        let mut access = Access::new();
        for info in integrations
            .list()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            let keys: Vec<String> = info.connections.iter().map(|c| c.key()).collect();
            {
                use std::hash::Hash;
                info.id.hash(&mut fingerprint);
                keys.hash(&mut fingerprint);
            }
            access.set(info.id.clone(), keys);
        }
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
        {
            use std::hash::Hash;
            let mut ids: Vec<&String> = configured.iter().collect();
            ids.sort();
            ids.hash(&mut fingerprint);
            connected.hash(&mut fingerprint);
            logins.hash(&mut fingerprint);
            copilot_login.hash(&mut fingerprint);
            plugin_state.hash(&mut fingerprint);
            serde_json::to_string(&claude.as_ref().map(|c| &c.catalog))
                .unwrap_or_default()
                .hash(&mut fingerprint);
            (&sign_in, chatgpt_on, openai_on, caps_on).hash(&mut fingerprint);
            serde_json::to_string(&policies)
                .unwrap_or_default()
                .hash(&mut fingerprint);
            accounts.hash(&mut fingerprint);
            format!("{local:?}").hash(&mut fingerprint);
            let mut supplied: Vec<(&String, &String)> = suppliers.iter().collect();
            supplied.sort();
            supplied.hash(&mut fingerprint);
        }
        // The Copilot plugin's loaded state is an input too: its revision when the cached catalog
        // was built (the initial `/models` load and every reload after a credential switch change it).
        let copilot = match (&host, key) {
            (Some(plugins), Some(key)) => plugins.copilot_enabled(key),
            _ => false,
        };
        let finish = |copilot_revision: u64| {
            use std::hash::{Hash, Hasher};
            let mut fingerprint = fingerprint.clone();
            copilot.hash(&mut fingerprint);
            copilot_revision.hash(&mut fingerprint);
            fingerprint.finish()
        };
        let copilot_revision =
            |host: &Arc<crate::plugins::Plugins>| if copilot { host.copilot.revision() } else { 0 };
        let current = finish(host.as_ref().map(copilot_revision).unwrap_or(0));
        let generation = self.models_dev.generation();
        if let Some((built, built_gen, catalog)) = &*state.catalog.lock()
            && *built == current
            && *built_gen == generation
        {
            return Ok(catalog.clone());
        }
        let store = |revision: u64, catalog: Catalog| {
            *state.catalog.lock() = Some((finish(revision), generation, catalog.clone()));
            state
                .builds
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            release_freed_memory();
            Ok(catalog)
        };
        // Upstream registers the OpenCode Zen provider plugin among the provider plugins, before the
        // configured-provider plugin (core/src/plugin/internal.ts `pre`/`post`).
        let build = |copilot: Option<catalog::copilot::State>| {
            let mut plugins: Vec<Box<dyn catalog::CatalogPlugin + Send>> = vec![
                Box::new(catalog::ModelsDevPlugin::new(snapshots.clone())),
                Box::new(catalog::DataPlugins::new(configured.clone())),
                Box::new(catalog::transforms::ProviderTransforms {
                    env: catalog::transforms::process_env(),
                    logins: logins.clone(),
                }),
            ];
            // opencode.provider.chatgpt (token sharing), ahead of the other provider plugins.
            if chatgpt_on {
                plugins.push(Box::new(catalog::openai::ChatGpt {
                    sign_in: sign_in.clone(),
                    sections: sections.clone(),
                    plan: catalog::models_dev::Snapshot::subscription(
                        &snapshots,
                        catalog::openai::CHATGPT_LIST,
                    ),
                }));
            }
            // opencode.provider.github.copilot (github-copilot.ts:216-244) with the location's loaded state.
            if let Some(state) = copilot {
                plugins.push(Box::new(catalog::copilot::GithubCopilot {
                    state,
                    login: copilot_login.clone(),
                }));
            }
            // opencode.provider.lmstudio and opencode.provider.ollama (before the OpenCode plugin).
            let (early, late): (Vec<_>, Vec<_>) = local
                .iter()
                .cloned()
                .partition(|d| d.kind != catalog::local::Kind::Vllm);
            plugins.push(Box::new(catalog::local::LocalProviders {
                providers: early,
            }));
            // opencode.provider.opencode: the Console document's providers (`integrate`), then the keyless provider.
            plugins.push(Box::new(catalog::config::IntegrationProviders {
                documents: integration_documents.clone(),
            }));
            plugins.push(Box::new(catalog::plugins::OpencodeZen { connected }));
            // Responses WebSocket transport defaults of the openai/azure/xai provider plugins.
            plugins.push(Box::new(catalog::plugins::ResponsesWebSockets));
            // opencode.provider.openai (Codex) and opencode.provider.openai-context-caps.
            if openai_on {
                plugins.push(Box::new(catalog::openai::OpenAi {
                    sign_in: sign_in.clone(),
                    sections: sections.clone(),
                    plan: catalog::models_dev::Snapshot::subscription(
                        &snapshots,
                        catalog::openai::CODEX_LIST,
                    ),
                }));
            }
            if caps_on {
                plugins.push(Box::new(catalog::openai::OpenAiContextCaps {
                    sign_in: sign_in.clone(),
                }));
            }
            // opencode.provider.vllm.
            plugins.push(Box::new(catalog::local::LocalProviders { providers: late }));
            // opencode.provider.claude-agent, the last provider plugin.
            if let Some(claude) = &claude {
                plugins.push(Box::new(crate::claude_agent::ProviderPlugin {
                    catalog: claude.catalog.clone(),
                }));
            }
            plugins.push(Box::new(config.clone()));
            plugins.push(Box::new(crate::policy::Providers {
                statements: policies.clone(),
                accounts: accounts.clone(),
                suppliers: suppliers.clone(),
            }));
            plugins
        };
        let (Some(plugins_host), Some(key)) = (host, key) else {
            let mut plugins = build(Some(catalog::copilot::State::default()));
            let post = plugins.len() - 2;
            return store(
                0,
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
        let key = key.to_string();
        let mut first = true;
        loop {
            let revision = copilot_revision(&plugins_host);
            let mut plugins = build(copilot.then(|| plugins_host.copilot.state(&key)));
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
                &access,
                async move |records| p1.provider_records(&k1, records).await,
                async move |models, default, records| {
                    p2.model_records(&k2, models, default, records).await
                },
            )
            .await;
            if !copilot || !first {
                return store(revision, catalog);
            }
            first = false;
            // The plugin loads when the location first needs it (upstream: on activation); the first
            // build waits for that load and is redone when it changed the state.
            let headers = catalog
                .provider(catalog::copilot::PROVIDER_ID)
                .and_then(|p| p.headers.clone());
            if !plugins_host
                .copilot
                .register(&key, integrations, headers)
                .await
            {
                return store(revision, catalog);
            }
        }
    }
}
