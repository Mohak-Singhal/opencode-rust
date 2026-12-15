//! The config and integration catalog plugins: custom provider definitions overlaid on the catalog.

use super::apply::{apply_limit, apply_model_config, apply_model_variants};
use super::{ConfigProvider, ModelSelection, parse_providers};
use crate::catalog::models_dev::{IntegrationMethod, IntegrationSpec};
use crate::catalog::registry::{CatalogPlugin, ModelEditor, ProviderEditor};
use crate::catalog::types::{ModelInfo, merge_headers, merge_overlay};
use crate::catalog::variant;
use indexmap::IndexMap;
use serde_json::Value;

#[derive(Debug, Clone)]
struct Definition {
    inherit: bool,
    base: Option<ModelInfo>,
}

/// The config provider plugin: configured providers (one entry per document occurrence, in order)
/// and the configured default model.
#[derive(Debug, Clone, Default)]
pub struct ConfigProviders {
    entries: Vec<(String, ConfigProvider)>,
    default_model: Option<ModelSelection>,
    /// The `identities` flag: only then does a provider's `identity` take effect (2.5.1).
    identities_enabled: bool,
    sources: Vec<(usize, IndexMap<String, Definition>)>,
}

/// `Object.assign(target, structuredClone(base))`: required fields replaced, optional fields replaced
/// only when the base defines them.
fn assign_model(target: &mut ModelInfo, base: &ModelInfo) {
    let b = base.clone();
    target.id = b.id;
    target.model_id = b.model_id;
    target.provider_id = b.provider_id;
    target.name = b.name;
    target.capabilities = b.capabilities;
    target.variants = b.variants;
    target.time = b.time;
    target.cost = b.cost;
    target.status = b.status;
    target.enabled = b.enabled;
    target.limit = b.limit;
    macro_rules! opt {
        ($($f:ident),*) => { $( if b.$f.is_some() { target.$f = b.$f; } )* };
    }
    opt!(
        canonical,
        family,
        compatibility,
        package,
        settings,
        headers,
        body
    );
}

/// What [`overlay_provider`] found before overlaying.
struct Overlaid {
    current_exists: bool,
    source_id: String,
    source_exists: bool,
    changed: bool,
}

/// `overlayProvider`: applies one configured provider, first copying its source when `canonical` points it at
/// another provider. An integration document's providers belong to its integration.
fn overlay_provider(
    editor: &mut ProviderEditor,
    id: &str,
    item: &ConfigProvider,
    integration_id: Option<&str>,
) -> Overlaid {
    let current = editor.get(id).map(|r| r.provider.canonical.clone());
    let current_exists = current.is_some();
    let current_canonical = current.flatten();
    let source_id = item
        .canonical
        .clone()
        .or_else(|| current_canonical.clone())
        .unwrap_or_else(|| id.to_string());
    let source_exists = editor.get(&source_id).is_some();
    let changed = item.canonical.is_some() && item.canonical != current_canonical;
    let source_provider = if changed && source_exists && source_id != id {
        editor.get(&source_id).map(|r| r.provider.clone())
    } else {
        None
    };
    editor.update(id, |provider| {
        if let Some(source) = source_provider {
            let own_id = provider.id.clone();
            let own_integration = provider.integration_id.clone();
            provider.name = source.name;
            provider.activation = source.activation;
            provider.package = source.package;
            if source.canonical.is_some() {
                provider.canonical = source.canonical;
            }
            if source.compatibility.is_some() {
                provider.compatibility = source.compatibility;
            }
            if source.settings.is_some() {
                provider.settings = source.settings;
            }
            if source.headers.is_some() {
                provider.headers = source.headers;
            }
            if source.body.is_some() {
                provider.body = source.body;
            }
            provider.id = own_id;
            provider.integration_id = own_integration;
        }
        if let Some(integration_id) = integration_id {
            provider.integration_id = Some(integration_id.to_string());
        }
        provider.activation = crate::catalog::types::Activation::Enabled;
        if item.canonical.is_some() {
            provider.canonical = item.canonical.clone();
        }
        // An empty name counts as omitted.
        if let Some(name) = item.name.as_ref().filter(|n| !n.is_empty()) {
            provider.name = name.clone();
        }
        if let Some(package) = &item.package {
            provider.package = package.clone();
        }
        if let Some(compatibility) = &item.compatibility {
            provider.compatibility = Some(
                provider
                    .compatibility
                    .clone()
                    .unwrap_or_default()
                    .merged(compatibility),
            );
        }
        if item.settings.is_some() {
            provider.settings = merge_overlay(provider.settings.as_ref(), item.settings.as_ref());
        }
        if item.headers.is_some() {
            provider.headers = merge_headers(provider.headers.as_ref(), item.headers.as_ref());
        }
        if item.body.is_some() {
            provider.body = merge_overlay(provider.body.as_ref(), item.body.as_ref());
        }
    });
    Overlaid {
        current_exists,
        source_id,
        source_exists,
        changed,
    }
}

/// A config document an integration connection contributes (`ConfigIntegration.Document`), as the catalog reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct IntegrationDocument {
    pub integration_id: String,
    /// `IntegrationConnection.key(document.connection)`: its providers only exist while this connection is the
    /// integration's active one.
    pub connection: String,
    pub providers: Vec<(String, ConfigProvider)>,
}

/// `ConfigProviderPlugin.integrate`: applies an integration document's providers at the integration plugin's
/// position in the provider chain, so provider plugins registered after it treat these providers as configured ones
/// rather than as their canonical provider, while user and project config still overlay them later. Each listed
/// model starts again from the catalog and takes the provider's package and URL; its models are complete here.
pub fn integrate(editor: &mut ProviderEditor, document: &IntegrationDocument) {
    for (id, item) in &document.providers {
        let Overlaid {
            source_id,
            source_exists,
            ..
        } = overlay_provider(editor, id, item, Some(&document.integration_id));
        for (mid, config) in item.models.iter().flatten() {
            let base = if source_exists {
                editor.get(&source_id).and_then(|source| {
                    config
                        .model_id
                        .as_ref()
                        .and_then(|m| source.models.get(m))
                        .or_else(|| source.models.get(mid))
                        .cloned()
                })
            } else {
                None
            };
            editor.update_model(id, mid, |model| {
                if let Some(base) = &base {
                    assign_model(model, base);
                }
                if item.package.is_some() {
                    model.package = None;
                }
                if item
                    .settings
                    .as_ref()
                    .is_some_and(|s| s.contains_key("baseURL"))
                    && let Some(settings) = model.settings.as_mut()
                {
                    settings.shift_remove("baseURL");
                }
                apply_model_config(model, config);
            });
            // Variants are spelled for the final package, which the update above normalizes from `aisdk:*`.
            let provider_package = editor.get(id).map(|r| r.provider.package.clone());
            editor.update_model(id, mid, |model| {
                if let Some(reasoning) = config
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.reasoning.as_ref())
                {
                    let mut probe = model.clone();
                    probe.package = model.package.clone().or_else(|| provider_package.clone());
                    model.variants = variant::resolve(&probe, &variant::supports(reasoning));
                }
                apply_model_variants(model, config);
            });
        }
        // Bound to the connection so its providers disappear as soon as the account changes or signs out.
        if let Some(record) = editor.get(id).cloned() {
            editor.add(
                record.provider,
                record.models.into_values().collect(),
                Some(document.connection.clone()),
            );
        }
    }
}

/// The integration plugins' `integrate` step (`OpencodePlugin`: the Console document's providers).
#[derive(Debug, Clone, Default)]
pub struct IntegrationProviders {
    pub documents: Vec<IntegrationDocument>,
}

impl CatalogPlugin for IntegrationProviders {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        for document in &self.documents {
            integrate(editor, document);
        }
    }
}

impl ConfigProviders {
    /// From one `providers` section.
    pub fn from_value(section: &Value) -> Self {
        Self::from_documents(std::slice::from_ref(section))
    }

    /// From the `providers` sections of every config document, in precedence order.
    pub fn from_documents(sections: &[Value]) -> Self {
        Self {
            entries: sections.iter().flat_map(parse_providers).collect(),
            ..Default::default()
        }
    }

    pub fn from_entries(entries: Vec<(String, ConfigProvider)>) -> Self {
        Self {
            entries,
            ..Default::default()
        }
    }

    /// The latest configured top-level `model`.
    pub fn with_identities_enabled(mut self, enabled: bool) -> Self {
        self.identities_enabled = enabled;
        self
    }

    pub fn with_default_model(mut self, selection: Option<ModelSelection>) -> Self {
        self.default_model = selection;
        self
    }

    pub fn entries(&self) -> &[(String, ConfigProvider)] {
        &self.entries
    }

    /// Integration registrations: a manual key method for new integrations and an env method when
    /// `env` is configured. `exists` reports integrations registered by earlier plugins.
    pub fn integrations(&self, exists: impl Fn(&str) -> bool) -> Vec<IntegrationSpec> {
        let mut known: Vec<String> = vec![];
        let mut out: Vec<IntegrationSpec> = vec![];
        for (id, provider) in &self.entries {
            // A provider that names an identity gets no key method of its own, and no entry
            // when it has no integration of its own (2.5.1).
            if self.identities_enabled
                && provider.identity.is_some()
                && !exists(id)
                && !known.contains(id)
            {
                continue;
            }
            let mut methods = vec![];
            if !exists(id) && !known.contains(id) {
                methods.push(IntegrationMethod::Key {
                    label: Some("Manually enter API Key".into()),
                });
            }
            if let Some(env) = &provider.env {
                methods.push(IntegrationMethod::Env { names: env.clone() });
            }
            known.push(id.clone());
            // An empty name counts as omitted.
            out.push(IntegrationSpec {
                id: id.clone(),
                name: provider.name.clone().filter(|n| !n.is_empty()),
                methods,
            });
        }
        out
    }
}

impl CatalogPlugin for ConfigProviders {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let mut next = vec![];
        for (index, (id, item)) in self.entries.iter().enumerate() {
            let Overlaid {
                current_exists,
                source_id,
                source_exists,
                changed,
            } = overlay_provider(editor, id, item, None);
            if self.identities_enabled
                && let Some(named) = &item.identity
            {
                let named = named.clone();
                editor.update(id, |provider| {
                    provider.experimental = Some(crate::catalog::types::ProviderExperimental {
                        identity: Some(named),
                    });
                });
            }
            let mut definitions: IndexMap<String, Definition> = IndexMap::new();
            for (mid, config) in item.models.iter().flatten() {
                let base = if source_exists {
                    editor.get(&source_id).and_then(|source| {
                        config
                            .model_id
                            .as_ref()
                            .and_then(|m| source.models.get(m))
                            .or_else(|| source.models.get(mid))
                            .cloned()
                    })
                } else {
                    None
                };
                let has = current_exists
                    && editor
                        .get(id)
                        .map(|r| r.models.contains_key(mid))
                        .unwrap_or(false);
                let inherit = changed || !has;
                definitions.insert(
                    mid.clone(),
                    Definition {
                        inherit,
                        base: base.clone(),
                    },
                );
                if !inherit {
                    continue;
                }
                editor.update_model(id, mid, |model| {
                    if let Some(base) = &base {
                        assign_model(model, base);
                    }
                    if item.package.is_some() {
                        model.package = None;
                    }
                });
            }
            // A configured provider baseURL replaces every catalog per-model endpoint, not only those of
            // configured models. Configured per-model settings are applied later and still win.
            if item
                .settings
                .as_ref()
                .is_some_and(|s| s.contains_key("baseURL"))
            {
                let with_base: Vec<String> = editor
                    .get(id)
                    .map(|r| {
                        r.models
                            .iter()
                            .filter(|(_, m)| {
                                m.settings
                                    .as_ref()
                                    .is_some_and(|s| s.contains_key("baseURL"))
                            })
                            .map(|(mid, _)| mid.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                for mid in with_base {
                    editor.update_model(id, &mid, |model| {
                        if let Some(settings) = model.settings.as_mut() {
                            settings.shift_remove("baseURL");
                        }
                    });
                }
            }
            next.push((index, definitions));
        }
        // Configured limits are seeded before plugin model transforms run.
        for (index, _) in &next {
            let (id, item) = &self.entries[*index];
            for (mid, config) in item.models.iter().flatten() {
                let Some(limit) = &config.limit else { continue };
                editor.update_model(id, mid, |model| apply_limit(model, limit));
            }
        }
        self.sources = next;
    }

    fn models(&mut self, editor: &mut ModelEditor<'_>) {
        if let Some(default) = &self.default_model {
            editor.set_default(&default.provider_id, &default.model);
        }
        for (index, definitions) in &self.sources {
            let (provider_id, item) = &self.entries[*index];
            for (mid, config) in item.models.iter().flatten() {
                let source = definitions.get(mid);
                let existing = editor.get(provider_id, mid);
                let had_variants = existing.is_some_and(|m| !m.variants.is_empty());
                let inherit = source.map(|s| s.inherit).unwrap_or(false) || existing.is_none();
                let base = source.and_then(|s| s.base.as_ref());
                editor.update(provider_id, mid, |model| {
                    if inherit && let Some(base) = base {
                        assign_model(model, base);
                        if item.package.is_some() {
                            model.package = None;
                        }
                        if item
                            .settings
                            .as_ref()
                            .map(|s| s.contains_key("baseURL"))
                            .unwrap_or(false)
                            && let Some(settings) = model.settings.as_mut()
                        {
                            settings.shift_remove("baseURL");
                        }
                    }
                    apply_model_config(model, config);
                });
                // Variants are spelled for the final package, which the update above normalizes from
                // `aisdk:*`.
                let provider_package = editor
                    .provider(provider_id)
                    .map(|r| r.provider.package.clone());
                editor.update(provider_id, mid, |model| {
                    // Configured reasoning replaces the base variants; configured variants still overlay them.
                    if let Some(reasoning) = config
                        .capabilities
                        .as_ref()
                        .and_then(|c| c.reasoning.as_ref())
                    {
                        let mut probe = model.clone();
                        probe.package = model.package.clone().or_else(|| provider_package.clone());
                        model.variants = variant::resolve(&probe, &variant::supports(reasoning));
                    }
                    apply_model_variants(model, config);
                });
                // Inherited variants are spelled for the base model's package, so a package override
                // needs fresh ones. A base without variants has no reasoning support to respell.
                let repackaged = base.is_some_and(|base| {
                    !base.variants.is_empty()
                        && editor.get(provider_id, mid).map(|m| &m.package) != Some(&base.package)
                });
                let reasoning = config
                    .capabilities
                    .as_ref()
                    .is_some_and(|c| c.reasoning.is_some());
                // Custom models start without variants, so non-empty variants here came from an earlier transform.
                if config.variants.is_none()
                    && !reasoning
                    && ((base.is_none() && !had_variants) || repackaged)
                {
                    editor.update(provider_id, mid, |model| {
                        let mut probe = model.clone();
                        probe.package = model.package.clone().or(provider_package);
                        model.variants = variant::resolve_default(&probe);
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::registry::ProviderEditor;
    use serde_json::json;

    fn build(enabled: bool) -> ProviderEditor {
        let mut plugin = ConfigProviders::from_value(&json!({
            "acme-gateway": {
                "identity": "acme",
                "settings": {"baseURL": "https://gw.example.com/v1"}
            }
        }))
        .with_identities_enabled(enabled);
        let mut editor = ProviderEditor::new();
        plugin.providers(&mut editor);
        editor
    }

    #[test]
    fn identity_sets_experimental_only_when_enabled() {
        let on = build(true);
        let provider = on.get("acme-gateway").expect("provider created");
        assert_eq!(
            provider
                .provider
                .experimental
                .as_ref()
                .and_then(|e| e.identity.as_deref()),
            Some("acme")
        );
        let off = build(false);
        let provider = off.get("acme-gateway").expect("provider created");
        assert!(provider.provider.experimental.is_none());
    }
}
