//! Plugin-contributed provider/model records, integrations, and search
//! providers (split from `contributions` for size; a second
//! `impl Plugins` block in a child module).

use std::collections::HashSet;
use std::hash::Hasher;
use std::sync::Arc;

use oc_plugin::{ApiError, LocationRef};
use serde_json::{Value, json};

use super::super::adapters::{PluginOAuth, PluginSearch, RenamedSearch};
use super::super::catalog::{CatalogValue, HashWriter, record_from_json, record_json};
use super::super::{NativeFn, Plugins, evict_catalog_cache};

impl Plugins {
    /// Whether a plugin transforms `domain` at the location.
    pub fn transforms(&self, key: &str, domain: &str) -> bool {
        self.host.get().is_some_and(|h| {
            h.transform_domains(&LocationRef::new(key.to_string()))
                .iter()
                .any(|d| d == domain)
        })
    }

    /// Provider records → plugin `provider` transforms → records.
    pub async fn provider_records(
        &self,
        key: &str,
        records: indexmap::IndexMap<String, oc_ai::catalog::ProviderRecord>,
    ) -> indexmap::IndexMap<String, oc_ai::catalog::ProviderRecord> {
        if !self.transforms(key, "provider") {
            return records;
        }
        // Catalog values are large: reuse the decoded result while the registrations and the
        // native records are unchanged.
        let revision = self.revision(key, "provider");
        let input = {
            let mut hasher = HashWriter::default();
            for record in records.values() {
                let _ = serde_json::to_writer(&mut hasher, &record.provider);
                let _ = serde_json::to_writer(&mut hasher, &record.models);
                let _ = serde_json::to_writer(&mut hasher, &record.source_connection);
            }
            hasher.0.finish()
        };
        if let Some((r, h, CatalogValue::Providers(cached))) = self
            .catalog_cache
            .lock()
            .get(&(key.to_string(), "provider".to_string()))
            && *r == revision
            && *h == input
        {
            return cached.clone();
        }
        let value = || json!({ "records": records.values().map(record_json).collect::<Vec<_>>() });
        let Some(mut out) = self.transform_catalog(key, "provider", input, value).await else {
            return records;
        };
        let mut next = indexmap::IndexMap::new();
        let items = match out.get_mut("records").map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        for item in items {
            // A record no transform touched comes back as `{"$same": id}` (the sidecar decodes
            // catalog records lazily): keep the native one.
            if let Some(id) = item.get("$same").and_then(Value::as_str) {
                if let Some(record) = records.get(id) {
                    next.insert(id.to_string(), record.clone());
                }
                continue;
            }
            match record_from_json(&item) {
                Some(record) => {
                    next.insert(record.provider.id.clone(), record);
                }
                None => tracing::warn!(record = %item, "invalid plugin provider record"),
            }
        }
        // Phase 8L prototype: with eviction enabled, retain nothing (the miss path above
        // already handles an absent entry, so concurrent readers simply re-transform).
        if !evict_catalog_cache() {
            self.catalog_cache.lock().insert(
                (key.to_string(), "provider".to_string()),
                (revision, input, CatalogValue::Providers(next.clone())),
            );
        }
        next
    }

    pub(super) fn revision(&self, key: &str, domain: &str) -> u64 {
        self.host
            .get()
            .map(|h| h.domain_revision(&LocationRef::new(key.to_string()), domain))
            .unwrap_or(0)
    }

    /// Available models (and the default) → plugin `model` transforms.
    pub async fn model_records(
        &self,
        key: &str,
        models: indexmap::IndexMap<String, indexmap::IndexMap<String, oc_ai::catalog::ModelInfo>>,
        default: Option<(String, String)>,
        records: indexmap::IndexMap<String, oc_ai::catalog::ProviderRecord>,
    ) -> (
        indexmap::IndexMap<String, indexmap::IndexMap<String, oc_ai::catalog::ModelInfo>>,
        Option<(String, String)>,
        indexmap::IndexMap<String, oc_ai::catalog::ProviderRecord>,
    ) {
        if !self.transforms(key, "model") {
            return (models, default, records);
        }
        let revision = self.revision(key, "model");
        let input = {
            let mut hasher = HashWriter::default();
            let _ = serde_json::to_writer(&mut hasher, &models);
            let _ = serde_json::to_writer(&mut hasher, &default);
            // The whole value sent to the sidecar, which keeps it under this fingerprint.
            for record in records.values() {
                let _ = serde_json::to_writer(&mut hasher, &record.provider);
                let _ = serde_json::to_writer(&mut hasher, &record.models);
                let _ = serde_json::to_writer(&mut hasher, &record.source_connection);
            }
            hasher.0.finish()
        };
        if let Some((r, h, CatalogValue::Models(cached, cached_default))) = self
            .catalog_cache
            .lock()
            .get(&(key.to_string(), "model".to_string()))
            && *r == revision
            && *h == input
        {
            return (cached.clone(), cached_default.clone(), records);
        }
        let value = || {
            let mut value = json!({
                "models": models.iter().map(|(pid, ms)| json!([pid, ms.values().collect::<Vec<_>>()])).collect::<Vec<_>>(),
                "providers": records.values().map(record_json).collect::<Vec<_>>(),
            });
            if let Some((p, m)) = &default {
                value["default"] = json!({ "providerID": p, "modelID": m });
            }
            value
        };
        let Some(mut out) = self.transform_catalog(key, "model", input, value).await else {
            return (models, default, records);
        };
        let mut next: indexmap::IndexMap<
            String,
            indexmap::IndexMap<String, oc_ai::catalog::ModelInfo>,
        > = indexmap::IndexMap::new();
        let items = match out.get_mut("models").map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        for mut item in items {
            let Some(pid) = item.get(0).and_then(Value::as_str).map(String::from) else {
                continue;
            };
            // Models no transform touched come back as `{"$same": true}`: keep the native ones.
            if item.get(1).is_some_and(|m| m.get("$same").is_some()) {
                let same = models.get(&pid).cloned().unwrap_or_default();
                next.insert(pid, same);
                continue;
            }
            let entry = next.entry(pid.clone()).or_default();
            let models = match item.get_mut(1).map(Value::take) {
                Some(Value::Array(models)) => models,
                _ => Vec::new(),
            };
            for model in models {
                match serde_json::from_value::<oc_ai::catalog::ModelInfo>(model) {
                    Ok(mut model) => {
                        model.provider_id = pid.clone();
                        oc_ai::catalog::native::rewrite_model(
                            &mut model,
                            records.get(&pid).map(|record| &record.provider),
                        );
                        entry.insert(model.id.clone(), model);
                    }
                    Err(error) => tracing::warn!(%error, "invalid plugin model"),
                }
            }
        }
        let default = out.get("default").and_then(|d| {
            Some((
                d.get("providerID")?.as_str()?.to_string(),
                d.get("modelID")?.as_str()?.to_string(),
            ))
        });
        // Phase 8L prototype: with eviction enabled, retain nothing (see `provider_records`).
        if !evict_catalog_cache() {
            self.catalog_cache.lock().insert(
                (key.to_string(), "model".to_string()),
                (
                    revision,
                    input,
                    CatalogValue::Models(next.clone(), default.clone()),
                ),
            );
        }
        (next, default, records)
    }

    /// Integrations: the native registrations (models.dev, provider and web-search plugins) →
    /// plugin `integration` transforms. Plugin OAuth methods authorize through their handles.
    /// The configured-provider registrations (`post`) follow in the caller.
    pub async fn integrations(&self, key: &str, integrations: &oc_ai::credentials::Integrations) {
        // The registry outlives catalog builds, where upstream rebuilds the State from its transforms: the
        // integrations plugins added last time go first, so a removed transform takes its additions with it.
        let added = self
            .plugin_integrations
            .lock()
            .remove(key)
            .unwrap_or_default();
        for id in &added {
            integrations.remove(id);
        }
        if !self.transforms(key, "integration") {
            return;
        }
        let refs = integrations.refs();
        let value = json!({
            "integrations": refs
                .iter()
                .map(|r| {
                    let methods = integrations.methods(&r.id);
                    json!({
                        "ref": { "id": r.id, "name": r.name },
                        "methods": methods.iter().map(|m| m.to_json()).collect::<Vec<_>>(),
                        "implementations": methods
                            .iter()
                            .filter(|m| m.kind() == "oauth")
                            .map(|m| json!({
                                "integrationID": r.id,
                                "method": m.to_json(),
                                "authorize": { "$fn": format!("rs:integration.{}.{}", r.id, m.id().unwrap_or_default()) },
                            }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
        });
        let out = self.transform(key, "integration", value).await;
        let items = out
            .get("integrations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let kept: HashSet<String> = items
            .iter()
            .filter_map(|i| {
                i.pointer("/ref/id")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .collect();
        let new: HashSet<String> = kept
            .iter()
            .filter(|id| !refs.iter().any(|r| r.id == **id))
            .cloned()
            .collect();
        self.plugin_integrations.lock().insert(key.to_string(), new);
        for r in &refs {
            if !kept.contains(&r.id) {
                integrations.remove(&r.id);
            }
        }
        for item in items {
            let Some(id) = item
                .pointer("/ref/id")
                .and_then(Value::as_str)
                .map(String::from)
            else {
                continue;
            };
            let name = item
                .pointer("/ref/name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            if refs
                .iter()
                .find(|r| r.id == id)
                .is_none_or(|r| r.name != name)
            {
                integrations.update(&id, |r| r.name = name.clone());
            }
            let methods: Vec<oc_ai::credentials::Method> = item
                .get("methods")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|m| serde_json::from_value(m).ok())
                .collect();
            for existing in integrations.methods(&id) {
                if !methods.iter().any(|m| m.same_slot(&existing)) {
                    integrations.remove_method(&id, &existing);
                }
            }
            let implementations = item
                .get("implementations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for method in methods {
                if method.kind() != "oauth" {
                    integrations.register_method(&id, method);
                    continue;
                }
                let implementation = implementations
                    .iter()
                    .find(|i| i.pointer("/method/id").and_then(Value::as_str) == method.id());
                let handle = |k: &str| {
                    implementation
                        .and_then(|i| i.get(k))
                        .and_then(oc_plugin::protocol::function_handle)
                        .map(String::from)
                };
                let Some(authorize) =
                    handle("authorize").filter(|h| oc_plugin::protocol::is_plugin_handle(h))
                else {
                    continue;
                };
                let oc_ai::credentials::Method::Oauth {
                    id: method_id,
                    label,
                    form,
                } = method
                else {
                    continue;
                };
                integrations.register_oauth(Arc::new(PluginOAuth {
                    plugins: self.me.clone(),
                    key: key.to_string(),
                    integration_id: id.clone(),
                    info: oc_ai::credentials::integration::OAuthMethodInfo {
                        id: method_id,
                        label,
                        form,
                    },
                    authorize,
                    refresh: handle("refresh"),
                    revoke: handle("revoke"),
                }));
            }
        }
    }

    /// Web search providers of location `key`: the built-in providers → plugin `websearch`
    /// transforms (a provider with an existing id replaces it in place; `default.set` sets the
    /// selection, which config still overrides). Providers a plugin adds execute through their
    /// handle; built-ins it kept (or wrapped) through `rs:websearch.<id>`.
    pub async fn search_providers(&self, key: &str) {
        let Some(base) = self.websearch.read().clone() else {
            return;
        };
        let Some(ws) = self.websearch_for(key) else {
            return;
        };
        let mut builtins = base.provider_list();
        if let Some(claude) = self.claude.websearch_provider(key).await {
            builtins.push(claude);
        }
        if !self.transforms(key, "websearch") {
            ws.set_providers(builtins);
            return;
        }
        for provider in &builtins {
            let handle = format!("rs:websearch.{}", provider.info().id);
            let provider = provider.clone();
            let f: NativeFn = Arc::new(move |args: Vec<Value>| {
                let provider = provider.clone();
                Box::pin(async move {
                    let query = args
                        .first()
                        .and_then(|a| a.get("query"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    match provider.execute(&query).await {
                        Ok(results) => Ok(serde_json::to_value(results).unwrap_or(Value::Null)),
                        Err(error) => Err(ApiError::new(error.message)),
                    }
                })
            });
            self.register_native(key, handle, f);
        }
        let value = json!({
            "providers": builtins
                .iter()
                .map(|p| {
                    let info = p.info();
                    json!({ "id": info.id, "name": info.name, "execute": { "$fn": format!("rs:websearch.{}", info.id) } })
                })
                .collect::<Vec<_>>(),
        });
        let out = self.transform(key, "websearch", value).await;
        let mut providers: Vec<Arc<dyn oc_tools::websearch::SearchProvider>> = Vec::new();
        for p in out
            .get("providers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (Some(id), Some(handle)) = (
                p.get("id").and_then(Value::as_str),
                p.get("execute")
                    .and_then(oc_plugin::protocol::function_handle),
            ) else {
                continue;
            };
            let name = p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let info = oc_tools::websearch::ProviderInfo {
                id: id.to_string(),
                name,
            };
            let native = handle
                .strip_prefix("rs:websearch.")
                .and_then(|n| builtins.iter().find(|b| b.info().id == n).cloned());
            let provider: Arc<dyn oc_tools::websearch::SearchProvider> = match native {
                // An untouched built-in keeps its own executor; a re-registered one runs it under its new id/name.
                Some(builtin) if builtin.info() == info => builtin,
                Some(builtin) => Arc::new(RenamedSearch {
                    inner: builtin,
                    info,
                }),
                None => Arc::new(PluginSearch {
                    plugins: self.me.clone(),
                    key: key.to_string(),
                    info,
                    handle: handle.to_string(),
                }),
            };
            providers.push(provider);
        }
        ws.set_providers(providers);
        if let Some(selection) = out
            .get("selection")
            .and_then(oc_tools::websearch::Selection::from_json)
        {
            ws.set_config_selection(Some(selection));
        }
    }
}
