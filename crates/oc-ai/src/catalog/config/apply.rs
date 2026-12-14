//! Applying a model's config section (limits, overrides, variants) and folding provider settings.

use super::{ConfigCost, ConfigCosts, ConfigLimit, ConfigModel};
use crate::catalog::types::{
    Cost, CostCache, ModelInfo, ModelTime, Variant, merge_capabilities, merge_headers,
    merge_overlay,
};
use crate::json::Object;
use serde_json::Value;

/// `{...model.limit, ...config.limit}`.
pub(super) fn apply_limit(model: &mut ModelInfo, limit: &ConfigLimit) {
    if let Some(context) = limit.context {
        model.limit.context = context;
    }
    if let Some(input) = limit.input {
        model.limit.input = Some(input);
    }
    if let Some(output) = limit.output {
        model.limit.output = output;
    }
}

/// Overlay one configured model onto a model definition: the identity, overlay, capability and
/// limit fields (the first model update of `opencode.config.provider`).
pub fn apply_model_config(model: &mut ModelInfo, config: &ConfigModel) {
    if let Some(kind) = &config.kind {
        model.kind = Some(kind.clone());
    }
    if let Some(family) = &config.family {
        model.family = Some(family.clone());
    }
    // An empty name counts as omitted.
    if let Some(name) = config.name.as_ref().filter(|n| !n.is_empty()) {
        model.name = name.clone();
    }
    if let Some(model_id) = &config.model_id {
        model.model_id = model_id.clone();
    }
    if let Some(date) = &config.release_date {
        model.time = ModelTime {
            released: crate::catalog::models_dev::released(date),
        };
    }
    if let Some(compatibility) = &config.compatibility {
        model.compatibility = Some(
            model
                .compatibility
                .clone()
                .unwrap_or_default()
                .merged(compatibility),
        );
    }
    if let Some(package) = &config.package {
        model.package = Some(package.clone());
    }
    if config.settings.is_some() {
        model.settings = merge_overlay(model.settings.as_ref(), config.settings.as_ref());
    }
    if config.headers.is_some() {
        model.headers = merge_headers(model.headers.as_ref(), config.headers.as_ref());
    }
    if config.body.is_some() {
        model.body = merge_overlay(model.body.as_ref(), config.body.as_ref());
    }
    if let Some(capabilities) = &config.capabilities {
        model.capabilities = merge_capabilities(capabilities, Some(&model.capabilities));
    }
    if let Some(limit) = &config.limit {
        apply_limit(model, limit);
    }
}

/// The variant, cost and `disabled` fields of one configured model (the second model update, after
/// the package is normalized).
pub fn apply_model_variants(model: &mut ModelInfo, config: &ConfigModel) {
    if let Some(variants) = &config.variants {
        for variant in variants {
            let position = match model.variants.iter().position(|v| v.id == variant.id) {
                Some(p) => p,
                None => {
                    model.variants.push(Variant {
                        id: variant.id.clone(),
                        ..Default::default()
                    });
                    model.variants.len() - 1
                }
            };
            let existing = &mut model.variants[position];
            if variant.settings.is_some() {
                existing.settings =
                    merge_overlay(existing.settings.as_ref(), variant.settings.as_ref());
            }
            if variant.headers.is_some() {
                existing.headers =
                    merge_headers(existing.headers.as_ref(), variant.headers.as_ref());
            }
            if variant.body.is_some() {
                existing.body = merge_overlay(existing.body.as_ref(), variant.body.as_ref());
            }
        }
    }
    if let Some(cost) = &config.cost {
        let items: Vec<&ConfigCost> = match cost {
            ConfigCosts::One(c) => vec![c],
            ConfigCosts::Many(c) => c.iter().collect(),
        };
        model.cost = items
            .into_iter()
            .map(|c| Cost {
                tier: c.tier.clone(),
                input: c.input,
                output: c.output,
                cache: CostCache {
                    read: c.cache.as_ref().and_then(|c| c.read).unwrap_or(0.0),
                    write: c.cache.as_ref().and_then(|c| c.write).unwrap_or(0.0),
                },
            })
            .collect();
    }
    if let Some(disabled) = config.disabled {
        model.enabled = !disabled;
    }
}

/// `ConfigProviderPlugin.foldSettings` (`plugin/provider/configured.ts`): fold a provider's settings
/// across config documents over the current settings.
pub fn fold_settings(sections: &[Value], id: &str, initial: Option<&Object>) -> Option<Object> {
    sections.iter().fold(initial.cloned(), |settings, section| {
        let overlay = section
            .get(id)
            .and_then(|p| p.get("settings"))
            .and_then(Value::as_object);
        merge_overlay(settings.as_ref(), overlay)
    })
}
