//! Catalog state, hook triggers, catalog transforms, and native function calls.

use oc_plugin::{ApiError, HookError, LocationRef};
use serde_json::{Value, json};

use super::{DomainChange, NativeFn, Plugins, hash_value};

impl Plugins {
    /// Records the catalog location `key` serves (`None`: the location closed).
    pub fn set_catalog(&self, key: &str, catalog: Option<oc_ai::catalog::Catalog>) {
        match catalog {
            Some(catalog) => self.catalogs.lock().insert(key.to_string(), catalog),
            None => self.catalogs.lock().remove(key),
        };
    }

    /// The latest catalog of location `key`.
    pub fn catalog(&self, key: &str) -> Option<oc_ai::catalog::Catalog> {
        self.catalogs.lock().get(key).cloned()
    }

    /// The configuration entries of location `key`'s latest activation.
    pub fn entries(&self, key: &str) -> Option<Vec<oc_config::schema::Entry>> {
        self.locations
            .lock()
            .get(key)?
            .location
            .as_ref()
            .map(|l| l.entries.clone())
    }

    /// Whether the built-in GitHub Copilot plugin runs at the location.
    pub fn copilot_enabled(&self, key: &str) -> bool {
        self.builtin_enabled(key, crate::provider_plugins::copilot::PLUGIN_ID)
    }

    pub fn litellm_enabled(&self, key: &str) -> bool {
        self.builtin_enabled(key, crate::provider_plugins::litellm::PLUGIN_ID)
    }

    /// Whether the built-in Azure plugin's Entra hooks apply to `provider_id`'s requests at the location.
    pub fn azure_hooks(&self, key: &str, provider_id: &str) -> bool {
        provider_id == crate::provider_plugins::azure::PROVIDER_ID
            && self.builtin_enabled(key, crate::provider_plugins::azure::PLUGIN_ID)
    }

    pub fn has_hook(&self, key: &str, hook: &str, provider_id: Option<&str>) -> bool {
        self.host
            .get()
            .is_some_and(|h| h.has_hook(&LocationRef::new(key.to_string()), hook, provider_id))
    }

    /// `PluginHooks.trigger`: runs the plugin callbacks of `hook` and returns the mutated event
    /// (the event itself, without IPC, when nothing is registered).
    pub async fn trigger(&self, key: &str, hook: &str, event: Value) -> Result<Value, HookError> {
        match self.host.get() {
            Some(host) => {
                host.trigger_hook(&LocationRef::new(key.to_string()), hook, event)
                    .await
            }
            None => Ok(event),
        }
    }

    /// `shell.create.before`: plugins may rewrite the command, cwd, timeout, shell and env.
    pub async fn shell_before(
        &self,
        key: &str,
        invocation: &mut oc_tools::host::ShellInvocation,
    ) -> Result<(), String> {
        if !self.has_hook(key, "shell.create.before", None) {
            return Ok(());
        }
        let event = json!({
            "command": invocation.command,
            "cwd": invocation.cwd,
            "timeout": invocation.timeout,
            "shell": invocation.shell,
            "env": invocation.env,
        });
        let out = self
            .trigger(key, "shell.create.before", event)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(v) = out.get("command").and_then(Value::as_str) {
            invocation.command = v.to_string();
        }
        if let Some(v) = out.get("cwd").and_then(Value::as_str) {
            invocation.cwd = v.to_string();
        }
        if let Some(v) = out.get("timeout").and_then(Value::as_f64) {
            invocation.timeout = v.max(0.0) as u64;
        }
        if let Some(v) = out.get("shell").and_then(Value::as_str) {
            invocation.shell = v.to_string();
        }
        if let Some(env) = out.get("env").and_then(Value::as_object) {
            invocation.env = env
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
        }
        Ok(())
    }

    /// The session's location key.
    pub fn session_key(&self, session_id: &str) -> Option<String> {
        self.db
            .session_get(session_id)
            .ok()
            .flatten()
            .map(|s| s.location.directory)
    }

    // ---------------------------------------------------------------------------- transforms

    /// Applies the plugin transforms of `domain` (registration order) to the native `pre` value.
    /// Cached until the registrations or the input change.
    pub async fn transform(&self, key: &str, domain: &str, value: Value) -> Value {
        let Some(host) = self.host.get() else {
            return value;
        };
        let location = LocationRef::new(key.to_string());
        if !host
            .transform_domains(&location)
            .iter()
            .any(|d| d == domain)
        {
            return value;
        }
        let revision = host.domain_revision(&location, domain);
        let input = hash_value(&value);
        let cache_key = (key.to_string(), domain.to_string());
        if let Some((r, h, out)) = self.cache.lock().get(&cache_key)
            && *r == revision
            && *h == input
        {
            return out.clone();
        }
        match host.transform_ref(&location, domain, &value).await {
            Ok(Some(out)) => {
                // The catalog domains keep their decoded result instead (`catalog_cache`): a raw
                // copy of every provider record and model would only double the memory held.
                if !matches!(domain, "provider" | "model") {
                    self.cache
                        .lock()
                        .insert(cache_key, (revision, input, out.clone()));
                }
                out
            }
            Ok(None) => value,
            Err(error) => {
                tracing::error!(%error, domain, "plugin transform failed");
                value
            }
        }
    }

    /// [`Plugins::transform`] of a catalog domain (`provider`, `model`), whose input holds every
    /// provider record and model: the sidecar keeps the input under its fingerprint `input`, so a
    /// rebuild with unchanged native records (e.g. after a plugin's `provider.reload()`) neither
    /// builds nor sends it again. `None` when no plugin transforms the domain or the transform failed.
    pub(super) async fn transform_catalog(
        &self,
        key: &str,
        domain: &str,
        input: u64,
        value: impl FnOnce() -> Value,
    ) -> Option<Value> {
        let host = self.host.get()?;
        match host
            .transform_keyed(&LocationRef::new(key.to_string()), domain, input, value)
            .await
        {
            Ok(out) => out,
            Err(error) => {
                tracing::error!(%error, domain, "plugin transform failed");
                None
            }
        }
    }

    /// A built-in plugin changed location `key`'s integrations (a connection status): `integration.updated` when
    /// the integration list's projection changed.
    pub fn integrations_changed(&self, key: &str) {
        self.notify_domain(
            key,
            "integration",
            Some(oc_schema::types::LocationRef {
                directory: key.to_string(),
                workspace_id: None,
            }),
        );
    }

    /// A built-in plugin's `ctx.provider.reload()` at location `key` (as a plugin's `provider.reload`).
    /// The model state depends on the providers, so it notifies too.
    pub fn provider_reload(&self, key: &str) {
        self.invalidate(key, "provider");
        let at = oc_schema::types::LocationRef {
            directory: key.to_string(),
            workspace_id: None,
        };
        self.notify_domain(key, "provider", Some(at.clone()));
        self.notify_domain(key, "model", Some(at));
        let _ = self.changes.send(DomainChange {
            key: key.to_string(),
            domain: "provider".into(),
        });
    }

    /// Drops a cached domain (`<domain>.reload`).
    pub fn invalidate(&self, key: &str, domain: &str) {
        self.catalog_cache
            .lock()
            .remove(&(key.to_string(), domain.to_string()));
        self.cache
            .lock()
            .remove(&(key.to_string(), domain.to_string()));
        self.catalog_changed(domain);
    }

    /// Marks cached catalog inputs stale when `domain` (`*`: every domain) feeds the catalog.
    pub(super) fn catalog_changed(&self, domain: &str) {
        if matches!(domain, "*" | "provider" | "model" | "integration") {
            self.catalog_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Fingerprint of everything plugins contribute to location `key`'s model catalog (which of
    /// `provider`/`model`/`integration` they transform, their registration revisions and reloads).
    /// [`crate::models::Models`] rebuilds a cached catalog when it changes.
    pub fn catalog_state(&self, key: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.catalog_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
            .hash(&mut hasher);
        if let Some(host) = self.host.get() {
            let location = LocationRef::new(key.to_string());
            let domains = host.transform_domains(&location);
            for domain in ["provider", "model", "integration"] {
                domains.iter().any(|d| d == domain).hash(&mut hasher);
                host.domain_revision(&location, domain).hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    pub(super) fn register_native(&self, key: &str, handle: String, f: NativeFn) {
        self.natives
            .lock()
            .entry(key.to_string())
            .or_default()
            .insert(handle, f);
    }

    /// Calls a native (`rs:`) function handle on behalf of a plugin.
    pub async fn invoke_native(
        &self,
        location: &LocationRef,
        handle: &str,
        args: Vec<Value>,
    ) -> Result<Value, ApiError> {
        let f = self
            .natives
            .lock()
            .get(&location.key())
            .and_then(|m| m.get(handle).cloned());
        match f {
            Some(f) => f(args).await,
            None => Err(ApiError::new(format!("Unknown function handle: {handle}"))),
        }
    }
}
