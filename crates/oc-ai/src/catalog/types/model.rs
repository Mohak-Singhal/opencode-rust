//! `Model.Info` data model: capabilities, cost, limits and the model record.

use super::compatibility::supports_text;
use super::{HeaderMap, de_num, ser_num};
use crate::json::Object;
use crate::types::Compatibility;
use oc_schema::types::FreeformFormat;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------------------------
// Model.Info
// ---------------------------------------------------------------------------------------------

/// `Model.Capabilities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    pub tools: bool,
    /// Freeform tool input formats advertised by the selected API. Absent or empty means JSON tools only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Vec<FreeformFormat>>,
    /// In-place tool-update capabilities explicitly enabled for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<String>>,
    pub input: Vec<String>,
    pub output: Vec<String>,
    /// Whether the model accepts a sampling temperature. Unknown when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    /// Whether the model accepts `topP`. Unknown when unset.
    #[serde(default, rename = "topP", skip_serializing_if = "Option::is_none")]
    pub top_p: Option<bool>,
    /// Whether the model accepts `topK`. Unknown when unset.
    #[serde(default, rename = "topK", skip_serializing_if = "Option::is_none")]
    pub top_k: Option<bool>,
}

impl Default for Capabilities {
    /// `Capabilities.default()`.
    fn default() -> Self {
        Self {
            tools: true,
            freeform: None,
            updates: None,
            input: vec!["text".into(), "image".into()],
            output: vec!["text".into()],
            temperature: None,
            top_p: None,
            top_k: None,
        }
    }
}

/// Partial capabilities (`Config.Model.Capabilities`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PartialCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    /// Unset falls back to the base model's formats; `[]` turns freeform tools off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Vec<FreeformFormat>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    #[serde(default, rename = "topP", skip_serializing_if = "Option::is_none")]
    pub top_p: Option<bool>,
    #[serde(default, rename = "topK", skip_serializing_if = "Option::is_none")]
    pub top_k: Option<bool>,
    /// `Config.Model.Reasoning` (models.dev v2 shape): rebuilds the variants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<crate::catalog::config::ConfigReasoning>,
}

/// `Model.mergeCapabilities`: partial config capabilities over a base, defaulting unset fields.
pub fn merge_capabilities(
    config: &PartialCapabilities,
    base: Option<&Capabilities>,
) -> Capabilities {
    let fallback = base.cloned().unwrap_or_default();
    Capabilities {
        tools: config.tools.unwrap_or(fallback.tools),
        freeform: config
            .freeform
            .clone()
            .or_else(|| base.and_then(|b| b.freeform.clone())),
        updates: config
            .updates
            .clone()
            .or_else(|| base.and_then(|b| b.updates.clone())),
        input: config.input.clone().unwrap_or(fallback.input),
        output: config.output.clone().unwrap_or(fallback.output),
        temperature: config.temperature.or(base.and_then(|b| b.temperature)),
        top_p: config.top_p.or(base.and_then(|b| b.top_p)),
        top_k: config.top_k.or(base.and_then(|b| b.top_k)),
    }
}

/// `Model.Cost.tier`: `{type: "context", size}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostTier {
    #[serde(rename = "type")]
    pub kind: String,
    pub size: i64,
}

impl CostTier {
    pub fn context(size: i64) -> Self {
        Self {
            kind: "context".into(),
            size,
        }
    }
}

/// `Model.Cost.cache`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CostCache {
    #[serde(serialize_with = "ser_num", deserialize_with = "de_num")]
    pub read: f64,
    #[serde(serialize_with = "ser_num", deserialize_with = "de_num")]
    pub write: f64,
}

/// `Model.Cost` (USD per million tokens).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<CostTier>,
    #[serde(serialize_with = "ser_num", deserialize_with = "de_num")]
    pub input: f64,
    #[serde(serialize_with = "ser_num", deserialize_with = "de_num")]
    pub output: f64,
    pub cache: CostCache,
}

/// `Model.Variant`: an overlay of settings (provider options), headers and body.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HeaderMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Object>,
}

/// `Model.Info.status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    Alpha,
    Beta,
    Deprecated,
    #[default]
    Active,
}

impl ModelStatus {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "alpha" => Some(Self::Alpha),
            "beta" => Some(Self::Beta),
            "deprecated" => Some(Self::Deprecated),
            "active" => Some(Self::Active),
            _ => None,
        }
    }
}

/// `Model.Info.time`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelTime {
    /// Epoch milliseconds (`Date.parse(release_date)`, `0` when unknown).
    #[serde(serialize_with = "ser_num", deserialize_with = "de_num")]
    pub released: f64,
}

/// `Model.Info.limit`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub context: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<i64>,
    pub output: i64,
}

impl Default for Limit {
    fn default() -> Self {
        Self {
            context: 200_000,
            input: None,
            output: 32_000,
        }
    }
}

/// `Model.Info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    /// API model id sent to the provider.
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// `Model.Type`: what the model produces, from models.dev (`chat`, `decision`, `image`, open-ended).
    /// Only chat models are offered for sessions; unset means chat.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    pub name: String,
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
    pub capabilities: Capabilities,
    pub variants: Vec<Variant>,
    /// Experimental: may change without compatibility guarantees (`Model.Info.experimental`, 2.4.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<ModelExperimental>,
    pub time: ModelTime,
    pub cost: Vec<Cost>,
    pub status: ModelStatus,
    pub enabled: bool,
    pub limit: Limit,
}

/// `Model.Info.experimental`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelExperimental {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<ModelSpeed>,
    #[serde(
        rename = "defaultVariant",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_variant: Option<String>,
}

/// `Model.Speed`: set on a model that is another model served faster or slower, such as "gpt-5.5-fast" for
/// "gpt-5.5". Clients offer it as a speed of that model instead of listing it. Only the opt-in `model_speeds` flag
/// lists such models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpeed {
    /// The same provider's model at its standard speed.
    pub base: String,
    /// The speed's name, such as "fast" or "flex".
    pub id: String,
    /// Whether it is faster than the standard speed. A slower speed trades latency for a lower price.
    pub faster: bool,
}

impl ModelInfo {
    /// `Model.Info.default(providerID, id)`.
    pub fn default_for(provider_id: &str, id: &str) -> Self {
        Self {
            id: id.into(),
            model_id: id.into(),
            provider_id: provider_id.into(),
            canonical: None,
            kind: None,
            family: None,
            name: id.into(),
            compatibility: None,
            package: None,
            settings: None,
            headers: None,
            body: None,
            capabilities: Capabilities::default(),
            variants: vec![],
            experimental: None,
            time: ModelTime { released: 0.0 },
            cost: vec![],
            status: ModelStatus::Active,
            enabled: true,
            limit: Limit::default(),
        }
    }

    /// `"<providerID>/<id>"`.
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider_id, self.id)
    }

    /// `ModelResolver.hasPackage`.
    pub fn has_package(&self) -> bool {
        self.package
            .as_deref()
            .map(|p| !p.is_empty())
            .unwrap_or(false)
    }

    pub fn supports_text(&self) -> bool {
        supports_text(&self.capabilities)
    }

    pub fn variant(&self, id: &str) -> Option<&Variant> {
        self.variants.iter().find(|v| v.id == id)
    }
}
