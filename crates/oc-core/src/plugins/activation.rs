//! Plugin activation and reload: ensuring a location's plugins are loaded, generations, and shutdown.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oc_plugin::{LoadRequest, LocationRef, Operation};
use serde_json::{Value, json};

use super::{
    BUILTIN_PLUGINS, PendingActivation, Plugins, RELEASE_TIMEOUT, activation_notifications,
    builtin_info, internal_plugins, operations,
};
use crate::location::Location;

impl Plugins {
    /// Activates the location's plugins when its configuration changed since the last load
    /// (`PluginSupervisor.activate`). Returns immediately; activation runs in the background and
    /// [`Plugins::await_activation`] waits for it.
    pub fn ensure(&self, location: &Arc<Location>) {
        self.ensure_with(location, false);
    }

    /// [`Plugins::ensure`] for a configuration reload (`config.updated`). Upstream's supervisor activates on
    /// that event (debounced), after the reloaded configuration notified: with a server that announces reloads
    /// ([`Plugins::defer_reload_activations`]), the activation starts at [`Plugins::release_reload`].
    pub fn ensure_reload(&self, location: &Arc<Location>) {
        self.ensure_with(
            location,
            self.defer_reloads
                .load(std::sync::atomic::Ordering::Relaxed),
        );
    }

    /// Reload activations wait for [`Plugins::release_reload`] from now on.
    pub fn defer_reload_activations(&self) {
        self.defer_reloads
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The location's configuration reload notified: start the activation it requested.
    pub fn release_reload(&self, key: &str) {
        let release = self
            .locations
            .lock()
            .get_mut(key)
            .and_then(|s| s.release.take());
        if let Some(release) = release {
            let _ = release.send(());
        }
    }

    pub(super) fn ensure_with(&self, location: &Arc<Location>, defer: bool) {
        self.local.observe(&location.key, &location.entries);
        self.litellm.observe(&location.key, &location.entries);
        let ops = operations(location);
        let fingerprint = serde_json::to_string(&ops).unwrap_or_default();
        let pending = {
            let mut locations = self.locations.lock();
            let state = locations.entry(location.key.clone()).or_default();
            state.location = Some(location.clone());
            if state.fingerprint.as_deref() == Some(fingerprint.as_str()) {
                return;
            }
            if ops.is_empty()
                && self.host.get().is_none_or(|h| {
                    h.packages(&LocationRef::new(location.key.clone()))
                        .is_empty()
                })
                && state.result.is_none()
                && !state.pending()
            {
                // Nothing configured and nothing running: built-ins only, no host needed.
                state.fingerprint = Some(fingerprint);
                state.announced.get_or_insert_with(Vec::new);
                state
                    .report_plugins
                    .get_or_insert_with(|| crate::skills::configured_plugins(location));
                return;
            }
            // Claim this configuration now: a second `ensure` for the same location (the runner and
            // the backend each load locations) must not start another load before this one runs.
            state.fingerprint = Some(fingerprint);
            // Only a location whose plugins already activated waits for its reload's notifications.
            let release = (defer && state.announced.is_some()).then(|| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                state.release = Some(tx);
                rx
            });
            (state.request(), release)
        };
        let me = self.me();
        let location = location.clone();
        tokio::spawn(async move {
            let (pending, release) = pending;
            if let Some(release) = release {
                // A reload whose notifications never come (a lost `config.updated`) must not stall activation.
                let _ = tokio::time::timeout(RELEASE_TIMEOUT, release).await;
            }
            me.activate(location, false, pending).await;
        });
    }

    /// Loads (or reloads) a location's plugins and waits for activation.
    pub async fn load(&self, location: Arc<Location>, force: bool) {
        let pending = self
            .locations
            .lock()
            .entry(location.key.clone())
            .or_default()
            .request();
        self.activate(location, force, pending).await;
    }

    /// Runs a requested activation once the location's earlier ones finished. Without `force` it is skipped
    /// when a later configuration superseded it (that one activates next: the supervisor activates the latest
    /// operations) or when its configuration is the one already active. A forced one activates the latest
    /// configuration.
    pub(super) async fn activate(
        &self,
        location: Arc<Location>,
        force: bool,
        mut pending: PendingActivation,
    ) {
        let _turn = pending.gate.clone().lock_owned().await;
        let key = location.key.clone();
        let Some((location, ops)) = self.claim_activation(location, force, &pending) else {
            return;
        };
        let browser = self.browser_generation(&key);
        let warming = self.generation_through(&key, crate::warming::PLUGIN_ID);
        let before = self.generation(&key);
        let host = self.host_or_create();
        let info = plugin_info(&location, &key);
        let blocked = managed_policy_block(&location);
        let result = host
            .load(LoadRequest {
                location: LocationRef::new(key.clone()),
                info,
                operations: ops,
                internal: internal_plugins(),
                blocked,
            })
            .await;
        let first = {
            let mut locations = self.locations.lock();
            let Some(state) = locations.get_mut(&key).filter(|s| {
                s.progress
                    .as_ref()
                    .is_some_and(|p| p.same_channel(&pending.progress))
            }) else {
                return;
            };
            state.result = Some(result);
            state.announced.is_none()
        };
        // The registry restarts every plugin from the first one whose (id, revision) changed.
        let after = self.generation(&key);
        let restart = after
            .iter()
            .zip(&before)
            .position(|(a, b)| a != b)
            .or((after.len() != before.len()).then(|| after.len().min(before.len())));
        let restarted = |id: &str| {
            restart.is_some_and(|r| {
                after
                    .iter()
                    .position(|(p, _)| p == id)
                    .is_some_and(|i| r <= i)
            })
        };
        if (first || restarted("opencode.skill"))
            && let Some(state) = self.locations.lock().get_mut(&key)
        {
            state.report_plugins = Some(crate::skills::configured_plugins(&location));
        }
        // The browser plugin's attachments end when it restarts or is disabled.
        if browser.is_some() && browser != self.browser_generation(&key) {
            self.browsers.restart(&key);
        }
        // So do the warming plugin's loops.
        if warming.is_some() && warming != self.generation_through(&key, crate::warming::PLUGIN_ID)
        {
            self.warming.close(&key);
        }
        // Every cached domain of this location may have changed.
        self.cache.lock().retain(|(k, _), _| *k != key);
        self.catalog_cache.lock().retain(|(k, _), _| *k != key);
        self.catalog_changed("*");
        let inventory = first.then(|| self.inventory(&key));
        if let Some(inventory) = inventory
            && let Some(state) = self.locations.lock().get_mut(&key)
        {
            state.announced = Some(inventory);
        }
        // Upstream's State shows each registration as soon as it is made: plugin web search providers are listed
        // once activation settles, now that `websearch.providers` callers no longer wait behind other routes.
        if first {
            self.search_providers(&key).await;
        }
        pending.settle();
        if !first {
            // The restart runs inside one `State.batch`: the States it touched notify (the gated ones when their
            // projection changed), then the inventory.
            if restart.is_some() {
                self.search_providers(&key).await;
                let at = Some(oc_schema::types::LocationRef {
                    directory: key.clone(),
                    workspace_id: None,
                });
                for domain in activation_notifications(
                    restarted(crate::policy::PLUGIN_ID),
                    restarted("opencode.config.provider"),
                ) {
                    self.notify_domain(&key, domain, at.clone());
                }
            }
            self.announce(&key);
            self.rebuild(&location).await;
        }
    }

    /// Takes the location's activation slot: `None` when the location closed, the activation was superseded or its
    /// configuration is already active. Otherwise records the configuration being loaded and returns the location
    /// (the latest one when superseded) with its plugin operations.
    fn claim_activation(
        &self,
        mut location: Arc<Location>,
        force: bool,
        pending: &PendingActivation,
    ) -> Option<(Arc<Location>, Vec<Operation>)> {
        let mut ops = operations(&location);
        let mut fingerprint = serde_json::to_string(&ops).unwrap_or_default();
        let key = location.key.clone();
        {
            let mut locations = self.locations.lock();
            // A location closed since the request has nothing to activate.
            let state = locations.get_mut(&key).filter(|s| {
                s.progress
                    .as_ref()
                    .is_some_and(|p| p.same_channel(&pending.progress))
            })?;
            let superseded = state.fingerprint.as_deref() != Some(fingerprint.as_str());
            let active =
                state.loaded.as_deref() == Some(fingerprint.as_str()) && state.result.is_some();
            if !force && (superseded || active) {
                return None;
            }
            if superseded && let Some(latest) = state.location.clone() {
                location = latest;
                ops = operations(&location);
                fingerprint = serde_json::to_string(&ops).unwrap_or_default();
            }
            state.fingerprint = Some(fingerprint.clone());
            state.loaded = Some(fingerprint);
            state.location = Some(location.clone());
            state.locals = ops
                .iter()
                .filter_map(|op| match op {
                    Operation::Add { target, .. } if Path::new(target).has_root() => {
                        Some(PathBuf::from(target))
                    }
                    _ => None,
                })
                .collect();
        }
        Some((location, ops))
    }

    /// `Plugin.awaitActivation`: waits until every requested activation of the location settled.
    pub async fn await_activation(&self, key: &str) {
        let rx = {
            let mut locations = self.locations.lock();
            let Some(state) = locations.get_mut(key) else {
                return;
            };
            state.progress().subscribe()
        };
        let mut rx = rx;
        let _ = rx
            .wait_for(|(requested, settled)| settled >= requested)
            .await;
    }

    /// Whether the location's first activation finished (plugins configured or not).
    pub fn activated(&self, key: &str) -> bool {
        self.locations
            .lock()
            .get(key)
            .is_some_and(|s| s.announced.is_some())
    }

    /// Whether the location has plugin operations (so its boot is asynchronous).
    pub fn has_operations(location: &Location) -> bool {
        !operations(location).is_empty()
    }

    /// The enabled plugins up to and including `opencode.browser`, as (id, revision) in boot order;
    /// `None` when the browser plugin is disabled. Unchanged, the browser plugin keeps running across an
    /// activation (`Plugin.activate`'s prefix diff).
    pub(super) fn browser_generation(&self, key: &str) -> Option<Vec<(String, String)>> {
        self.generation_through(key, crate::browser::PLUGIN_ID)
    }

    /// The enabled plugins up to and including `id` (`None` when it is disabled): the plugin restarted or stopped
    /// when this changes.
    pub(super) fn generation_through(&self, key: &str, id: &str) -> Option<Vec<(String, String)>> {
        let entries = self.generation(key);
        let index = entries.iter().position(|(p, _)| p == id)?;
        Some(entries[..=index].to_vec())
    }

    /// The enabled plugins as (id, revision) in boot order.
    pub(super) fn generation(&self, key: &str) -> Vec<(String, String)> {
        let locations = self.locations.lock();
        match locations.get(key).and_then(|s| s.result.as_ref()) {
            Some(result) => result
                .resolution
                .plugins
                .iter()
                .map(|p| match p {
                    oc_plugin::supervisor::Entry::Internal(id) => {
                        (id.clone(), "internal".to_string())
                    }
                    oc_plugin::supervisor::Entry::Package(p) => (p.id.clone(), p.revision.clone()),
                })
                .collect(),
            None => BUILTIN_PLUGINS
                .iter()
                .map(|id| (id.to_string(), "internal".to_string()))
                .collect(),
        }
    }

    /// Closes a location's plugins (cleanup functions run) and forgets its state.
    pub async fn close(&self, key: &str) {
        self.browsers.close_location(key);
        self.copilot.close(key);
        self.litellm.close(key);
        // The Claude Agent plugin's scope ends; live `claude` processes are handed over to the next owner.
        self.claude.close(key);
        self.local.close(key);
        let state = self.locations.lock().remove(key);
        self.websearch_by_key.lock().remove(key);
        self.plugin_integrations.lock().remove(key);
        self.cache.lock().retain(|(k, _), _| k != key);
        self.catalog_cache.lock().retain(|(k, _), _| k != key);
        self.catalog_changed("*");
        self.natives.lock().remove(key);
        if state.is_some_and(|s| s.result.is_some())
            && let Some(host) = self.host.get()
        {
            host.close_location(&LocationRef::new(key.to_string()))
                .await;
        }
        // The location's AI SDK models and SDKs (`AISDK` is a location node upstream).
        if let Some(host) = self.host.get() {
            host.aisdk_close(&LocationRef::new(key.to_string())).await;
        }
    }

    /// Stops the sidecar (server exit).
    pub async fn shutdown(&self) {
        if let Some(host) = self.host.get() {
            host.shutdown().await;
        }
    }

    /// `plugin.list`: the location's inventory in upstream order.
    pub fn inventory(&self, key: &str) -> Vec<Value> {
        let locations = self.locations.lock();
        match locations.get(key).and_then(|s| s.result.as_ref()) {
            Some(result) => {
                // The sidecar's latest inventory (a plugin disabled after a failing transform).
                let mut result = result.clone();
                if let Some(host) = self.host.get() {
                    let packages = host.packages(&LocationRef::new(key.to_string()));
                    if !packages.is_empty() {
                        result.packages = packages;
                    }
                }
                result.inventory(builtin_info)
            }
            None => BUILTIN_PLUGINS.iter().map(|id| builtin_info(id)).collect(),
        }
    }

    /// Enabled plugin ids (built-in gating), `None` when the location loaded no operations.
    pub fn enabled(&self, key: &str) -> Option<Vec<String>> {
        self.locations
            .lock()
            .get(key)
            .and_then(|s| s.result.as_ref())
            .map(|r| r.resolution.enabled_ids())
    }

    /// Whether a built-in plugin is enabled at the location (`-opencode.browser`, `-*`, ...).
    pub fn builtin_enabled(&self, key: &str, id: &str) -> bool {
        self.enabled(key)
            .is_none_or(|ids| ids.iter().any(|i| i == id))
    }

    // ---------------------------------------------------------------------------------- hooks

    /// The server version (`App.Info.version`).
    pub fn version(&self) -> &str {
        self.app_info["version"].as_str().unwrap_or_default()
    }
}

/// The `info` a plugin load request carries: the location's directory and project.
fn plugin_info(location: &Location, key: &str) -> serde_json::Value {
    json!({
        "directory": key,
        "project": {
            "id": location.project.id,
            "directory": location.project.directory.display().to_string(),
            "canonical": location.project.canonical.display().to_string(),
        },
    })
}

/// `PluginModule.load`: managed policy (`plugin.use` against what npm would
/// install, or the spec as written) blocks a plugin before it loads. Every
/// config statement counts, even with `opencode.config.policy` disabled.
fn managed_policy_block(location: &Location) -> Option<oc_plugin::host::BlockedFn> {
    let statements = crate::policy::statements(&location.entries);
    (!statements.is_empty()).then(|| {
        Arc::new(move |target: &str, spec: &str| {
            let plugin_use = |effect: oc_config::schema::PolicyEffect| {
                statements.iter().any(|p| {
                    p.action == oc_config::schema::PolicyAction::PluginUse && p.effect == effect
                })
            };
            // A spec npm can't parse names nothing a rule could match, so any
            // `plugin.use` deny blocks it (2.5.1 #69172).
            if target.is_empty() {
                return plugin_use(oc_config::schema::PolicyEffect::Deny);
            }
            // A deny also matches the spec as written. A Git or URL source is
            // only allowed by its exact source or a bare `*`, since a wildcard
            // over a URL is not a safe boundary.
            statements
                .iter()
                .rev()
                .find(|p| p.action == oc_config::schema::PolicyAction::PluginUse)
                .is_some_and(|p| {
                    if p.effect == oc_config::schema::PolicyEffect::Deny {
                        oc_config::policy::wildcard_match(target, &p.resource)
                            || oc_config::policy::wildcard_match(spec, &p.resource)
                    } else {
                        oc_config::policy::wildcard_match(target, &p.resource)
                    }
                })
        }) as oc_plugin::host::BlockedFn
    })
}
