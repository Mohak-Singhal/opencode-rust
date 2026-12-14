//! Custom providers from config (`packages/core/src/config/plugin/provider.ts`,
//! `packages/schema/src/config/provider.ts`) and the v1 `provider` section migration
//! (`packages/core/src/v1/config/migrate.ts:106-245`).

use super::models_dev::{IntegrationMethod, IntegrationSpec};
use super::registry::{CatalogPlugin, ModelEditor, ProviderEditor};
use super::types::{
    Cost, CostCache, CostTier, HeaderMap, ModelInfo, ModelTime, PartialCapabilities, Variant,
    aisdk, catalog_compatibility, compatibility_from_interleaved, merge_capabilities,
    merge_headers, merge_overlay, parse_model_ref, provider_compatibility,
};
use super::variant;
use crate::json::Object;
use crate::types::Compatibility;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod apply;
mod migrate;
mod plugin;

use apply::*;
pub use apply::{apply_model_config, apply_model_variants, fold_settings};
pub use migrate::{compatible_model, migrate_provider, migrate_provider_id, migrate_v1_providers};
pub use plugin::{ConfigProviders, IntegrationDocument, IntegrationProviders, integrate};

/// `Config.Model.Cost.Cache`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigCostCache {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<f64>,
}

/// `Config.Model.Cost`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigCost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<CostTier>,
    pub input: f64,
    pub output: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<ConfigCostCache>,
}

/// `Cost | Cost[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigCosts {
    One(ConfigCost),
    Many(Vec<ConfigCost>),
}

/// `Config.Model.Limit`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigLimit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<i64>,
}

/// `Config.Model.Reasoning.budget`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigReasoningBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
}

/// `Config.Model.Reasoning`: models.dev v2's `capabilities.reasoning`. OpenCode builds the model's
/// variants from it; no control means none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigReasoning {
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ConfigReasoningBudget>,
}

/// `Config.Model`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigModel {
    #[serde(rename = "modelID", default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// `Model.Type`: lets a custom model be listed as another type (image, decision…).
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `YYYY-MM-DD` or `YYYY-MM`; sets `time.released`.
    #[serde(
        rename = "releaseDate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HeaderMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<PartialCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variants: Option<Vec<Variant>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ConfigCosts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<ConfigLimit>,
}

/// `Config.Provider`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigProvider {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// `Provider.Compatibility`: defaults for every model of this provider; model compatibility
    /// overrides individual fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HeaderMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<IndexMap<String, ConfigModel>>,
}

/// Parse one `providers` config section; entries that do not decode are skipped.
pub fn parse_providers(section: &Value) -> Vec<(String, ConfigProvider)> {
    let Some(object) = section.as_object() else {
        return vec![];
    };
    object
        .iter()
        .filter_map(|(id, raw)| match serde_json::from_value::<ConfigProvider>(raw.clone()) {
            Ok(mut provider) => {
                provider.compatibility = provider.compatibility.as_ref().map(provider_compatibility);
                if let Some(models) = provider.models.as_mut() {
                    for model in models.values_mut() {
                        model.compatibility = model.compatibility.as_ref().map(catalog_compatibility);
                    }
                }
                Some((id.clone(), provider))
            }
            Err(error) => {
                tracing::warn!(provider = %id, error = %error, "Invalid provider configuration");
                None
            }
        })
        .collect()
}

/// `Config.ModelSelection`: `"provider/model[#variant]"` or `{providerID, model, variant?}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    pub provider_id: String,
    pub model: String,
    pub variant: Option<String>,
}

impl ModelSelection {
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => {
                let r = parse_model_ref(s).ok()?;
                Some(Self {
                    provider_id: r.provider_id,
                    model: r.id,
                    variant: r.variant,
                })
            }
            Value::Object(o) => Some(Self {
                provider_id: o.get("providerID")?.as_str()?.to_string(),
                model: o.get("model")?.as_str()?.to_string(),
                variant: o.get("variant").and_then(Value::as_str).map(String::from),
            }),
            _ => None,
        }
    }
}
