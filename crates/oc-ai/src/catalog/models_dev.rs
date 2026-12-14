//! models.dev catalog: fetch, cache, bundled snapshot and normalization
//! (`packages/core/src/models-dev.ts`, `packages/core/src/models-dev/v1.ts`,
//! `packages/core/src/plugin/models-dev.ts`). The catalog is models.dev's v2 API; v1 catalogs from
//! `OPENCODE_MODELS_PATH` or a custom mirror are converted first ([`super::models_dev_v1`]).

use super::config::{ConfigReasoning, ConfigReasoningBudget};
use super::models_dev_v1::{is_v1, to_v2};
use super::native::{NativeContext, native};
use super::types::{
    Activation, CATALOG_PACKAGES, Capabilities, Cost, CostCache, CostTier, HeaderMap, Limit,
    ModelExperimental, ModelInfo, ModelSpeed, ModelStatus, ModelTime, ProviderInfo, Variant, aisdk,
    headers_from_value, package_name, supports_text,
};
use super::variant;
use crate::json::Object;
use crate::types::{Compatibility, FreeformFormat};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

mod cost;
mod decode;
mod normalize;
mod route;
mod service;
mod sources;

pub use cost::released;
use cost::*;
use decode::*;
pub use normalize::{
    BEDROCK_PROFILE_ONLY_IDS, DROPPED_PROVIDERS, decode_catalog, decode_snapshot, filter_snapshots,
    model_included, normalize, normalize_streaming, normalize_with_options,
    normalize_with_recommended,
};
pub use route::BUILDS_OWN_URL;
use route::*;
pub use service::ModelsDev;
use sources::*;
pub use sources::{
    CachedCatalogText, CatalogCache, HttpGet, HttpResponse, MemoryCache, ModelsDevError,
    ModelsDevOptions, ReqwestGet, bundled, user_agent,
};

/// Default catalog source.
pub const DEFAULT_SOURCE: &str = "https://models.opencode.ai";
/// KV key for the default source. Versioned so an entry cached for another catalog query is never read: v1 was the
/// v1 API, v2 had no realtime models.
pub const DEFAULT_CACHE_KEY: &str = "models-dev:v3:catalog";
/// Cache freshness and refresh interval.
pub const TTL: Duration = Duration::from_secs(5 * 60);
/// Fetch timeout (covers retries).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Bundled snapshot of the catalog at [`CATALOG_PATH`].
pub const SNAPSHOT: &str = include_str!("../../../../assets/models-dev/snapshot.txt");

/// One voice model a provider's catalog entry speaks (`ModelsDev.VoiceModel`): a realtime model that answers
/// in speech and calls tools, by the first API it speaks.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VoiceEntry {
    pub id: String,
    pub name: String,
    pub api: String,
    pub release_date: String,
}

/// One normalized provider (`ModelsDev.Snapshot`).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub info: ProviderInfo,
    pub models: Vec<ModelInfo>,
    /// The provider's voice models (`voices`): listed by `Voice.models` even without a connection.
    pub voices: Vec<VoiceEntry>,
    pub environment: Vec<String>,
    /// On `openai` only: the model IDs (modes included) each ChatGPT subscription sign-in can use; see
    /// [`OPENAI_SUBSCRIPTIONS`].
    pub subscriptions: Option<IndexMap<String, Vec<String>>>,
}

impl Snapshot {
    /// The model IDs models.dev lists for one OpenAI subscription sign-in (`openai-codex`, `openai-chatgpt`) in a
    /// catalog. `None` when the catalog has no list for it (a cache or bundled snapshot from before it was added, or
    /// a custom mirror) or the list is empty, so callers fall back to their own rules: an empty list is treated as
    /// missing, so a bad catalog edit can't hide every model (`OpenAISubscriptionModels.track`).
    pub fn subscription(data: &[Snapshot], list: &str) -> Option<Vec<String>> {
        data.iter()
            .find(|s| s.info.id == "openai")
            .and_then(|s| s.subscriptions.as_ref())
            .and_then(|lists| lists.get(list))
            .filter(|ids| !ids.is_empty())
            .cloned()
    }
}

/// `cacheKey(source)`.
pub fn cache_key(source: &str) -> String {
    if source == DEFAULT_SOURCE {
        return DEFAULT_CACHE_KEY.to_string();
    }
    format!("models-dev:v3:catalog:{}", oc_util::hash::fast(source))
}

/// The keys earlier versions cached the catalog under: the unversioned v1 key and the v2 key (removed at startup).
pub fn legacy_cache_keys(key: &str) -> Vec<String> {
    ["models-dev:", "models-dev:v2:"]
        .iter()
        .map(|prefix| key.replacen("models-dev:v3:", prefix, 1))
        .collect()
}

/// `bodyDigest(text)`: SHA-256 hex.
pub fn body_digest(text: &str) -> String {
    oc_util::hash::sha256(text)
}

// ---------------------------------------------------------------------------------------------
// Decoding: only the fields opencode reads are decoded. Unknown keys are ignored, and a model that
// doesn't match is skipped rather than failing the whole catalog.
// ---------------------------------------------------------------------------------------------

/// The model types opencode keeps (`TYPES`). Only chat models are offered for sessions; the others
/// are listed on request, realtime ones as voice models.
pub const TYPES: &[&str] = &[
    "chat",
    "decision",
    "image",
    "video",
    "realtime",
    "embedding",
    "transcription",
];

/// Temporary stopgap until the official v2 models.dev API, which returns these by default: the ChatGPT subscription
/// sign-ins (Codex, Sign in with ChatGPT) serve a subset of OpenAI's models. models.dev lists each as a provider it
/// hides unless asked for. They never become providers here: their model IDs are attached to `openai`, for that
/// sign-in's plugin to read (`OPENAI_SUBSCRIPTIONS`).
pub const OPENAI_SUBSCRIPTIONS: &[&str] = &["openai-codex", "openai-chatgpt"];

/// `catalogPath`: the experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI
/// subscription lists included.
pub const CATALOG_PATH: &str = "/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt";

/// An integration auth method registered by catalog plugins.
#[derive(Debug, Clone, PartialEq)]
pub enum IntegrationMethod {
    /// `{type: "key", label?}`.
    Key { label: Option<String> },
    /// `{type: "env", names}`.
    Env { names: Vec<String> },
}

/// Integration registration (`integrations.update` + `integrations.method.update`).
#[derive(Debug, Clone, PartialEq)]
pub struct IntegrationSpec {
    pub id: String,
    pub name: Option<String>,
    pub methods: Vec<IntegrationMethod>,
}

/// Integrations registered by the models.dev plugin: providers with env vars get a key method and an
/// env method listing every variable.
pub fn integrations(data: &[Snapshot]) -> Vec<IntegrationSpec> {
    // The models.dev plugin registers integrations from its filtered snapshots, so the deprecated alias
    // providers never become integrations (core/src/plugin/models-dev.ts `snapshots`).
    data.iter()
        .filter(|p| !p.environment.is_empty() && !DROPPED_PROVIDERS.contains(&p.info.id.as_str()))
        .map(|p| IntegrationSpec {
            id: p.info.id.clone(),
            name: Some(p.info.name.clone()),
            methods: vec![
                IntegrationMethod::Key { label: None },
                IntegrationMethod::Env {
                    names: p.environment.clone(),
                },
            ],
        })
        .collect()
}

#[cfg(test)]
mod tests;
