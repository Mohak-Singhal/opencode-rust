//! Provider folds: configured providers, overlays, capabilities, cost and models.

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::schema::{Capabilities, Cost, CostCache, Entry, Provider, ProviderModel, Variant};

use super::documents;

/// `configuredProviders`: every `(id, provider)` from all documents in order.
pub fn configured_providers(entries: &[Entry]) -> Vec<(&String, &Provider)> {
    documents(entries)
        .flat_map(|(_, i)| i.providers.iter().flatten())
        .collect()
}

/// `Provider.mergeOverlay`: records recurse, other values replace.
pub fn merge_overlay(
    base: Option<&Map<String, Value>>,
    overlay: Option<&Map<String, Value>>,
) -> Option<Map<String, Value>> {
    match (base, overlay) {
        (None, o) => o.cloned(),
        (Some(b), None) => Some(b.clone()),
        (Some(b), Some(o)) => {
            let mut out = b.clone();
            for (key, right) in o {
                let merged = match (b.get(key), right) {
                    (Some(Value::Object(l)), Value::Object(r)) => {
                        Value::Object(merge_overlay(Some(l), Some(r)).unwrap_or_default())
                    }
                    _ => right.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Some(out)
        }
    }
}

/// `Provider.mergeHeaders`: case-insensitive; the last spelling and value win, position of the
/// first occurrence is kept.
pub fn merge_headers(
    base: Option<&IndexMap<String, String>>,
    overlay: Option<&IndexMap<String, String>>,
) -> Option<IndexMap<String, String>> {
    match (base, overlay) {
        (None, o) => o.cloned(),
        (Some(b), None) => Some(b.clone()),
        (Some(b), Some(o)) => {
            let mut map: IndexMap<String, (String, String)> = IndexMap::new();
            for (k, v) in b.iter().chain(o.iter()) {
                map.insert(k.to_lowercase(), (k.clone(), v.clone()));
            }
            Some(map.into_values().collect())
        }
    }
}

/// Full capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedCapabilities {
    pub tools: bool,
    pub input: Vec<String>,
    pub output: Vec<String>,
}

impl Default for ResolvedCapabilities {
    fn default() -> Self {
        ResolvedCapabilities {
            tools: true,
            input: vec!["text".into(), "image".into()],
            output: vec!["text".into()],
        }
    }
}

/// `Model.mergeCapabilities(config, base)`.
pub fn merge_capabilities(
    config: &Capabilities,
    base: Option<&ResolvedCapabilities>,
) -> ResolvedCapabilities {
    let fallback = base.cloned().unwrap_or_default();
    ResolvedCapabilities {
        tools: config.tools.unwrap_or(fallback.tools),
        input: config.input.clone().unwrap_or(fallback.input),
        output: config.output.clone().unwrap_or(fallback.output),
    }
}

/// Configured cost normalized to an array with cache defaults `0`.
pub fn normalize_cost(cost: &crate::schema::CostSetting) -> Vec<Cost> {
    cost.as_slice()
        .iter()
        .map(|c| Cost {
            tier: c.tier.clone(),
            input: c.input.clone(),
            output: c.output.clone(),
            cache: Some(CostCache {
                read: Some(
                    c.cache
                        .as_ref()
                        .and_then(|x| x.read.clone())
                        .unwrap_or(0.into()),
                ),
                write: Some(
                    c.cache
                        .as_ref()
                        .and_then(|x| x.write.clone())
                        .unwrap_or(0.into()),
                ),
            }),
        })
        .collect()
}

fn settings_map<T: Serialize>(v: &Option<T>) -> Option<Map<String, Value>> {
    v.as_ref()
        .and_then(|s| serde_json::to_value(s).ok())
        .and_then(|v| v.as_object().cloned())
}

fn json_map(v: &Option<IndexMap<String, Value>>) -> Option<Map<String, Value>> {
    v.as_ref()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Composite overlay of all documents' provider entries per id (field rules of
/// `config/plugin/provider.ts`, without catalog inheritance which needs the registry):
/// scalars replace, `settings`/`body` deep-merge, `headers` merge case-insensitively, models
/// overlay per field (compatibility shallow, capabilities field-wise, variants by id, cost/limit
/// as configured).
pub fn providers(entries: &[Entry]) -> IndexMap<String, Provider> {
    let mut out: IndexMap<String, Provider> = IndexMap::new();
    for (id, item) in configured_providers(entries) {
        let current = out.entry(id.clone()).or_default();
        if item.canonical.is_some() {
            current.canonical = item.canonical.clone();
        }
        if item.name.is_some() {
            current.name = item.name.clone();
        }
        if item.env.is_some() {
            current.env = item.env.clone();
        }
        if item.package.is_some() {
            current.package = item.package.clone();
        }
        if let Some(c) = &item.compatibility {
            let mut merged = current.compatibility.clone().unwrap_or_default();
            merged.0.overlay(&c.0);
            current.compatibility = Some(merged);
        }
        if item.settings.is_some() {
            let merged = merge_overlay(
                settings_map(&current.settings).as_ref(),
                settings_map(&item.settings).as_ref(),
            );
            current.settings =
                merged.and_then(|m| crate::decode::Decode::decode(&Value::Object(m)));
        }
        if item.headers.is_some() {
            current.headers = merge_headers(current.headers.as_ref(), item.headers.as_ref());
        }
        if item.body.is_some() {
            current.body = merge_overlay(
                json_map(&current.body).as_ref(),
                json_map(&item.body).as_ref(),
            )
            .map(|m| m.into_iter().collect());
        }
        for (model_id, config) in item.models.iter().flatten() {
            let models = current.models.get_or_insert_with(IndexMap::new);
            let model = models.entry(model_id.clone()).or_default();
            overlay_model(model, config);
        }
    }
    out
}

/// Overlay one configured model onto an accumulated model definition.
pub fn overlay_model(model: &mut ProviderModel, config: &ProviderModel) {
    if config.family.is_some() {
        model.family = config.family.clone();
    }
    if config.name.is_some() {
        model.name = config.name.clone();
    }
    if config.model_id.is_some() {
        model.model_id = config.model_id.clone();
    }
    if config.release_date.is_some() {
        model.release_date = config.release_date.clone();
    }
    if let Some(c) = &config.compatibility {
        let mut merged = model.compatibility.clone().unwrap_or_default();
        merged.overlay(c);
        model.compatibility = Some(merged);
    }
    if config.package.is_some() {
        model.package = config.package.clone();
    }
    if config.settings.is_some() {
        let merged = merge_overlay(
            settings_map(&model.settings).as_ref(),
            settings_map(&config.settings).as_ref(),
        );
        model.settings = merged.and_then(|m| crate::decode::Decode::decode(&Value::Object(m)));
    }
    if config.headers.is_some() {
        model.headers = merge_headers(model.headers.as_ref(), config.headers.as_ref());
    }
    if config.body.is_some() {
        model.body = merge_overlay(
            json_map(&model.body).as_ref(),
            json_map(&config.body).as_ref(),
        )
        .map(|m| m.into_iter().collect());
    }
    if let Some(c) = &config.capabilities {
        let base = model.capabilities.clone().unwrap_or_default();
        model.capabilities = Some(Capabilities {
            tools: c.tools.or(base.tools),
            freeform: c.freeform.clone().or(base.freeform),
            input: c.input.clone().or(base.input),
            output: c.output.clone().or(base.output),
            temperature: c.temperature.or(base.temperature),
            reasoning: c.reasoning.clone().or(base.reasoning),
        });
    }
    if let Some(variants) = &config.variants {
        let list = model.variants.get_or_insert_with(Vec::new);
        for variant in variants {
            let existing = match list.iter().position(|v| v.id == variant.id) {
                Some(i) => &mut list[i],
                None => {
                    list.push(Variant {
                        id: variant.id.clone(),
                        settings: None,
                        headers: None,
                        body: None,
                    });
                    list.last_mut().expect("variant was just pushed")
                }
            };
            if variant.settings.is_some() {
                let merged = merge_overlay(
                    settings_map(&existing.settings).as_ref(),
                    settings_map(&variant.settings).as_ref(),
                );
                existing.settings =
                    merged.and_then(|m| crate::decode::Decode::decode(&Value::Object(m)));
            }
            if variant.headers.is_some() {
                existing.headers =
                    merge_headers(existing.headers.as_ref(), variant.headers.as_ref());
            }
            if variant.body.is_some() {
                existing.body = merge_overlay(
                    json_map(&existing.body).as_ref(),
                    json_map(&variant.body).as_ref(),
                )
                .map(|m| m.into_iter().collect());
            }
        }
    }
    if let Some(cost) = &config.cost {
        model.cost = Some(crate::schema::CostSetting::Tiers(normalize_cost(cost)));
    }
    if config.disabled.is_some() {
        model.disabled = config.disabled;
    }
    if let Some(limit) = &config.limit {
        let mut merged = model.limit.clone().unwrap_or_default();
        if limit.context.is_some() {
            merged.context = limit.context;
        }
        if limit.input.is_some() {
            merged.input = limit.input;
        }
        if limit.output.is_some() {
            merged.output = limit.output;
        }
        model.limit = Some(merged);
    }
}
