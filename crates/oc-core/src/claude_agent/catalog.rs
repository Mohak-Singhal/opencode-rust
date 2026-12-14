//! The saved model catalog, its conversion to catalog models and the provider transform.

use std::collections::HashMap;

use oc_ai::catalog::registry::{CatalogPlugin, ProviderEditor};
use oc_ai::catalog::types::{Activation, Capabilities, Limit, ModelInfo, ProviderInfo, Variant};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{PACKAGE, PROVIDER_ID};

/// One model of the saved catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub efforts: Vec<String>,
    #[serde(
        rename = "contextWindow",
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "js_number"
    )]
    pub context_window: Option<f64>,
    #[serde(
        rename = "resolvedModel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved_model: Option<String>,
}

/// The model list kept between starts (plugin KV `models`), so opencode can list models without running `claude`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(
        rename = "priceSource",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub price_source: Option<String>,
    pub models: Vec<CatalogModel>,
}

pub(super) const CATALOG_KEY: &str = "models";

/// Numbers saved like JSON.stringify writes them (integral floats without a fraction).
fn js_number<S: serde::Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) => oc_ai::json::num(*v).serialize(serializer),
        None => serializer.serialize_none(),
    }
}

impl Catalog {
    /// `Schema.decodeUnknownOption(Catalog)`; a malformed value is no catalog.
    pub fn decode(value: Option<&Value>) -> Option<Catalog> {
        let object = value?.as_object()?;
        if object.get("priceSource").is_some_and(|v| !v.is_string()) {
            return None;
        }
        for model in object.get("models")?.as_array()? {
            let m = model.as_object()?;
            let strings = |k: &str| m.get(k).is_some_and(Value::is_string);
            if !strings("id")
                || !strings("name")
                || !m
                    .get("efforts")
                    .and_then(Value::as_array)
                    .is_some_and(|e| e.iter().all(Value::is_string))
            {
                return None;
            }
            if m.get("contextWindow").is_some_and(|v| !v.is_number())
                || m.get("resolvedModel").is_some_and(|v| !v.is_string())
            {
                return None;
            }
        }
        serde_json::from_value(Value::Object(object.clone())).ok()
    }
}

/// `PRICE_SOURCES`: Mantle is Bedrock serving Anthropic's API, so it uses Anthropic's prices.
fn price_provider(api_provider: &str) -> Option<&'static str> {
    Some(match api_provider {
        "firstParty" | "anthropicAws" | "anthropicGoogleCloud" | "mantle" => "anthropic",
        "bedrock" => "amazon-bedrock",
        "vertex" => "google-vertex",
        "foundry" => "azure",
        _ => return None,
    })
}

/// A subscription covers usage, and a custom base URL or an enterprise gateway can bill anything, so they show no cost.
pub fn price_source(account: &Value, base_url: Option<&str>) -> Option<String> {
    if base_url.is_some_and(|u| !u.is_empty()) {
        return None;
    }
    let provider = account.get("apiProvider").and_then(Value::as_str)?;
    if provider == "firstParty" && account.get("apiKeySource").is_none() {
        return None;
    }
    price_provider(provider).map(String::from)
}

/// Context windows only come from the full check, so a chat's startup report keeps the saved ones.
pub fn from_claude(models: &[Value], saved: &[CatalogModel]) -> Vec<CatalogModel> {
    let known: HashMap<&str, Option<f64>> = saved
        .iter()
        .map(|m| (m.id.as_str(), m.context_window))
        .collect();
    models
        .iter()
        .filter_map(|model| {
            let value = model
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // "default" follows Claude Code's own default, which can change under a running opencode session
            if value == "default" {
                return None;
            }
            Some(CatalogModel {
                id: value.to_string(),
                name: model
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                efforts: model
                    .get("supportedEffortLevels")
                    .and_then(Value::as_array)
                    .map(|e| {
                        e.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                context_window: model
                    .get("contextWindow")
                    .and_then(Value::as_f64)
                    .or_else(|| known.get(value).copied().flatten()),
                resolved_model: model
                    .get("resolvedModel")
                    .and_then(Value::as_str)
                    .map(String::from),
            })
        })
        .collect()
}

/// `toModel(model, prices)`.
pub fn to_model(
    model: &CatalogModel,
    prices: Option<&indexmap::IndexMap<String, ModelInfo>>,
) -> ModelInfo {
    let mut info = ModelInfo::default_for(PROVIDER_ID, &model.id);
    // The 1M context version's price tiers are on the base model
    let id = model.resolved_model.as_deref().unwrap_or(&model.id);
    let id = id.strip_suffix("[1m]").unwrap_or(id);
    // Mantle names models `anthropic.claude-…`, and Vertex lists current models as `claude-…@default`
    let priced = prices.and_then(|p| {
        p.get(id)
            .or_else(|| p.get(id.strip_prefix("anthropic.").unwrap_or(id)))
            .or_else(|| p.get(&format!("{id}@default")))
    });
    info.name = model.name.clone();
    // The SDK reports context windows before a prompt, but not output limits. 0 means unknown in OpenCode.
    info.limit = Limit {
        context: model
            .context_window
            .map(|c| c as i64)
            .unwrap_or(Limit::default().context),
        input: None,
        output: 0,
    };
    // OpenCode picks the title model by family (Model.small).
    info.family = model
        .id
        .contains("haiku")
        .then(|| "claude-haiku".to_string());
    info.capabilities = Capabilities {
        tools: true,
        input: vec!["text".into(), "image".into(), "pdf".into()],
        output: vec!["text".into()],
        ..Capabilities::default()
    };
    info.variants = model
        .efforts
        .iter()
        .map(|effort| Variant {
            id: effort.clone(),
            settings: Some(
                json!({ "effort": effort })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
            headers: None,
            body: None,
        })
        .collect();
    info.cost = priced.map(|m| m.cost.clone()).unwrap_or_default();
    info
}

/// The provider transform (`ClaudeProvider.register`), run among the provider plugins.
pub struct ProviderPlugin {
    pub catalog: Catalog,
}

impl CatalogPlugin for ProviderPlugin {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let prices = self
            .catalog
            .price_source
            .as_deref()
            .and_then(|s| editor.get(s))
            .map(|r| r.models.clone());
        let models = self
            .catalog
            .models
            .iter()
            .map(|m| to_model(m, prices.as_ref()))
            .collect();
        let mut info = ProviderInfo::empty(PROVIDER_ID);
        info.name = "Claude Agent".into();
        info.activation = Activation::Auto;
        info.package = format!("aisdk:{PACKAGE}");
        editor.add(info, models, None);
    }
}
