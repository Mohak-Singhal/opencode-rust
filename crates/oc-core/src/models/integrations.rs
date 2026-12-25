//! Per-location integrations: registration of the built-ins, ChatGPT credential migration, and OpenAI sign-in.

use std::sync::Arc;

use oc_ai::catalog;
use oc_ai::credentials::{CredentialValue, Integrations};
use serde_json::Value;

use super::{LocationIntegrations, Models, PluginKv, method};

impl Models {
    pub(super) fn location_integrations(&self, key: &str) -> Arc<LocationIntegrations> {
        let mut created = false;
        let state = self
            .by_location
            .lock()
            .entry(key.to_string())
            .or_insert_with(|| {
                created = true;
                let integrations = Integrations::new(self.store.clone());
                integrations.set_lock_root(self.lock_root.lock().clone());
                LocationIntegrations::new(integrations)
            })
            .clone();
        if created && let Some(plugins) = self.plugins.read().as_ref() {
            plugins.azure.register(key, state.integrations.clone());
            plugins
                .google_ai_plan
                .register(key, state.integrations.clone());
            plugins.local.register(key, state.integrations.clone());
        }
        state
    }

    /// The integration registry of location `key` (`None`: the location-less one).
    pub fn integrations_for(&self, key: Option<&str>) -> Arc<Integrations> {
        match key {
            Some(key) => self.location_integrations(key).integrations.clone(),
            None => self.integrations.clone(),
        }
    }

    /// Drops the registry of a closed location (its attempts end with it, like upstream's scope).
    pub fn close_location(&self, key: &str) {
        self.by_location.lock().remove(key);
        if let Some(plugins) = self.plugins.read().as_ref() {
            plugins.openai.remove(key);
            plugins.azure.remove(key);
            plugins.google_ai_plan.remove(key);
            plugins.local.unregister(key);
            plugins.litellm.close(key);
            plugins.warming.close(key);
            plugins.set_catalog(key, None);
        }
    }

    /// How many times the catalog of location `key` (`None`: the default location) was built (a
    /// cached catalog is reused until one of its inputs changes).
    pub fn catalog_builds(&self, key: Option<&str>) -> u64 {
        let state = match key {
            Some(k) => self.by_location.lock().get(k).cloned(),
            None => Some(self.default_location.clone()),
        };
        state.map_or(0, |s| s.builds.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Runs plugin `provider`/`model` transforms in catalog builds of plugin locations.
    pub fn set_plugins(&self, plugins: Arc<crate::plugins::Plugins>) {
        *self.plugins.write() = Some(plugins.clone());
        plugins.local.set_models_dev(self.models_dev.clone());
        for (key, state) in self.by_location.lock().iter() {
            plugins.azure.register(key, state.integrations.clone());
            plugins
                .google_ai_plan
                .register(key, state.integrations.clone());
            plugins.local.register(key, state.integrations.clone());
        }
    }

    /// Whether `integration_id` has at least one stored credential row in SQLite.
    /// Allows callers like `console_refresh` to skip loading the full models.dev catalog
    /// when no credential exists for the integration.
    pub fn has_stored_credential(&self, integration_id: &str) -> bool {
        use rusqlite::OptionalExtension;
        self.db
            .with(|c| {
                c.query_row(
                    "SELECT 1 FROM credential WHERE integration_id = ? LIMIT 1",
                    [integration_id],
                    |_| Ok(()),
                )
                .optional()
            })
            .ok()
            .flatten()
            .is_some()
    }

    /// Location `key`'s integration registry with the models.dev and built-in plugin registrations (methods and
    /// OAuth implementations) applied, so its connections resolve before the location's catalog is built.
    pub async fn prepared_integrations(&self, key: &str) -> Arc<Integrations> {
        let state = self.location_integrations(key);
        if let Ok(snapshots) = self.models_dev.get().await {
            for spec in catalog::models_dev::integrations(&snapshots) {
                if let Some(name) = &spec.name {
                    state
                        .integrations
                        .update(&spec.id, |r| r.name = name.clone());
                }
                for m in &spec.methods {
                    state.integrations.register_method(&spec.id, method(m));
                }
            }
            self.register_builtin_integrations(&state, &snapshots, &[], &[]);
        }
        state.integrations.clone()
    }

    /// The provider and web-search plugins' integration registrations (crate::integrations), replayed after the
    /// models.dev ones on every catalog build, like upstream's integration State rebuild.
    pub(super) fn register_builtin_integrations(
        &self,
        state: &Arc<LocationIntegrations>,
        snapshots: &[catalog::models_dev::Snapshot],
        sections: &[Value],
        entries: &[oc_config::schema::Entry],
    ) {
        let integrations = &state.integrations;
        let initial = snapshots.iter().filter_map(|s| {
            s.info
                .settings
                .clone()
                .map(|settings| (s.info.id.clone(), settings))
        });
        let environment = crate::integrations::Environment {
            env: oc_ai::credentials::process_env(),
            home: crate::integrations::global_home(),
            settings: crate::integrations::settings(initial, sections),
            azure_cli: which::which("az").is_ok(),
            flow_ctx: oc_ai::credentials::http::FlowContext::new(self.user_agent.clone()),
            litellm_enabled: true, // v2.6.0: litellm is always enabled.
            bifrost_enabled: oc_config::flag::enabled(entries, "bifrost"),
            portkey_enabled: oc_config::flag::enabled(entries, "portkey"),
        };
        crate::integrations::register(integrations, &environment);
        self.register_identity_methods(state, integrations, entries);
        state.oauth.call_once(|| {
            // chatgpt.ts:218-237: the saved client of the `openai` integration's active connection.
            let chatgpt_client_id = oc_ai::credentials::flows::chatgpt::active_connection_client_id(
                Arc::downgrade(integrations),
            );
            crate::integrations::register_oauth(
                integrations,
                crate::integrations::OAuthDeps {
                    ctx: oc_ai::credentials::http::FlowContext::new(self.user_agent.clone()),
                    env: oc_ai::credentials::process_env(),
                    google_storage: Arc::new(PluginKv::new(
                        self.db.clone(),
                        "opencode.provider.google-ai-plan",
                    )),
                    chatgpt_storage: Arc::new(PluginKv::new(
                        self.db.clone(),
                        "opencode.provider.chatgpt",
                    )),
                    chatgpt_client_id,
                },
            );
        });
    }

    /// `opencode.config.identity`: a provider that uses an OIDC identity
    /// offers "Sign in with <identity>" first among its methods (2.5.1).
    /// Re-registered on every build; stale registrations are removed.
    fn register_identity_methods(
        &self,
        state: &Arc<LocationIntegrations>,
        integrations: &Arc<Integrations>,
        entries: &[oc_config::schema::Entry],
    ) {
        let mut current: Vec<(String, String)> = Vec::new();
        {
            // v2.6.0: identities are always enabled.
            let identities = crate::identity::configured(entries);
            let mut by_provider: std::collections::HashMap<String, (String, Option<String>)> =
                std::collections::HashMap::new();
            for (provider_id, provider) in oc_config::fold::configured_providers(entries) {
                if let Some(named) = &provider.identity {
                    by_provider.insert(provider_id.clone(), (named.clone(), provider.name.clone()));
                }
            }
            let mut provider_ids: Vec<String> = by_provider.keys().cloned().collect();
            provider_ids.sort();
            for provider_id in provider_ids {
                let (named, _provider_name) = &by_provider[&provider_id];
                let Some(info) = identities.get(named) else {
                    continue;
                };
                if !matches!(info, oc_config::schema::IdentityInfo::Oidc { .. }) {
                    continue;
                }
                integrations.register_oauth_first(Arc::new(
                    crate::identity::IdentityOidcMethod::new(
                        &provider_id,
                        named,
                        info.clone(),
                        self.identities.clone(),
                    ),
                ));
                current.push((provider_id, format!("identity:{named}")));
            }
        }
        let mut previous = state.identity_methods.lock();
        for (provider_id, method_id) in previous.iter() {
            if !current.contains(&(provider_id.clone(), method_id.clone())) {
                integrations.remove_method(
                    provider_id,
                    &oc_ai::credentials::integration::Method::Oauth {
                        id: method_id.clone(),
                        label: String::new(),
                        form: None,
                    },
                );
            }
        }
        *previous = current;
    }

    /// The ChatGPT plugin's startup migration (chatgpt.ts): token-sharing credentials saved under
    /// the `chatgpt-browser` method move to `chatgpt-token-sharing`, and the models they carried move
    /// to the plugin's storage unless it already has a valid copy. Runs once.
    pub(super) async fn migrate_chatgpt_credentials(&self) {
        use catalog::openai::{
            INTEGRATION_ID, legacy_token_sharing, model_cache_key, remote_models,
        };
        self.chatgpt_migrated
            .get_or_init(|| async {
                let storage = PluginKv::new(self.db.clone(), catalog::openai::CHATGPT_PLUGIN_ID);
                let Ok(saved) = self.store.list(INTEGRATION_ID).await else {
                    return;
                };
                for credential in saved {
                    let CredentialValue::Oauth {
                        method_id,
                        refresh,
                        access,
                        expires,
                        metadata,
                    } = &credential.value
                    else {
                        continue;
                    };
                    let Some((client_id, models, rest)) =
                        legacy_token_sharing(method_id, metadata.as_ref())
                    else {
                        continue;
                    };
                    let key = model_cache_key(&client_id);
                    let cached = oc_ai::credentials::KvStore::get(&storage, &key)
                        .await
                        .ok()
                        .flatten();
                    if let Some(models) = models
                        && !remote_models(cached.as_ref())
                    {
                        let _ = oc_ai::credentials::KvStore::set(&storage, &key, models).await;
                    }
                    let value = CredentialValue::Oauth {
                        method_id: oc_ai::credentials::flows::chatgpt::METHOD_ID.into(),
                        refresh: refresh.clone(),
                        access: access.clone(),
                        expires: *expires,
                        metadata: Some(rest),
                    };
                    let update = oc_ai::credentials::store::CredentialUpdate {
                        label: None,
                        value: Some(value),
                    };
                    if let Err(error) = self.store.update(&credential.id, update).await {
                        tracing::warn!(%error, "failed to migrate a ChatGPT credential");
                    }
                }
            })
            .await;
    }

    /// The OpenAI provider plugins' loaded state for a location: how the `openai` integration's
    /// active connection signs in, read from its stored credential without resolving it (`storedCredential`),
    /// so loading never refreshes a token and a token that cannot be refreshed still signs in as its method
    /// (keeping the token-sharing safeguards). Loaded again only when the active connection changes.
    pub(super) async fn openai_sign_in(
        &self,
        state: &LocationIntegrations,
    ) -> catalog::openai::SignIn {
        let integrations = &state.integrations;
        let connection = integrations
            .active(catalog::openai::INTEGRATION_ID)
            .await
            .ok()
            .flatten();
        let key = connection.as_ref().map(|c| c.key());
        if let Some((loaded, sign_in)) = &*state.openai.lock()
            && *loaded == key
        {
            return sign_in.clone();
        }
        let credential = match &connection {
            Some(oc_ai::credentials::integration::ConnectionInfo::Credential { id, .. }) => {
                integrations
                    .store()
                    .get(id)
                    .await
                    .ok()
                    .flatten()
                    .map(|stored| stored.value)
            }
            _ => None,
        };
        let sign_in = catalog::openai::SignIn::from_connection(key.as_deref(), credential.as_ref());
        *state.openai.lock() = Some((key, sign_in.clone()));
        sign_in
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_stored_credential_tracks_credential_rows() {
        let db = oc_storage::Database::memory().unwrap();
        let bus = crate::bus::Bus::new(db.clone());
        let models = Models::new(db.clone(), bus, "test", "0.0.0");

        assert!(!models.has_stored_credential("opencode"));
        assert!(!models.has_stored_credential("openai"));

        db.with(|c| {
            c.execute(
                "INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated)
                 VALUES ('cred_1', 'opencode', 'test', '{\"type\":\"key\",\"key\":\"k\"}', 1, 0, 0)",
                [],
            )
        })
        .unwrap();

        assert!(models.has_stored_credential("opencode"));
        assert!(!models.has_stored_credential("openai"));

        db.with(|c| c.execute("DELETE FROM credential WHERE id = 'cred_1'", []))
            .unwrap();

        assert!(!models.has_stored_credential("opencode"));
    }
}
