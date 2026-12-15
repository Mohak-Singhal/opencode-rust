//! Native package loading, resolve options and the resolved runtime model.

use super::error::{InitializationPhase, ResolveError};
use crate::catalog::types::{BUILTIN_PACKAGES, Capabilities, Cost, Limit, ModelInfo, ProviderInfo};
use crate::error::ProviderConfigurationError;
use crate::json::Object;
use crate::route::{LanguageModel, Route};
use crate::types::HttpTimeout;
use oc_schema::types::ModelRef;
use std::sync::Arc;

/// Native package loader (`Provider.loadPackage` + `module.model(modelID, settings)`).
pub trait PackageLoader: Send + Sync {
    /// Whether the package can be loaded (else a `load` initialization error).
    fn has(&self, specifier: &str) -> bool;
    fn model(
        &self,
        specifier: &str,
        model_id: &str,
        settings: &Object,
    ) -> Result<LanguageModel, ProviderConfigurationError>;
}

/// The bundled native packages ([`crate::providers::language_model`]).
pub struct NativePackages;

impl PackageLoader for NativePackages {
    fn has(&self, specifier: &str) -> bool {
        BUILTIN_PACKAGES.contains(&specifier)
    }
    fn model(
        &self,
        specifier: &str,
        model_id: &str,
        settings: &Object,
    ) -> Result<LanguageModel, ProviderConfigurationError> {
        crate::providers::language_model(specifier, model_id, settings)
    }
}

pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type CompactionSupportFn = Arc<dyn Fn(&Route) -> bool + Send + Sync>;

/// The identity token a provider named in config sends (2.5.1): resolved by
/// the caller per request, because renewal needs the credential store.
#[derive(Debug, Clone, PartialEq)]
pub struct IdentityAuth {
    /// The identity ID the provider names (`experimental.identity`).
    pub named: String,
    /// Its current token.
    pub token: String,
    /// The selected variant's headers with every `{identity:<id>}` already
    /// replaced; `None` keeps the model's own headers.
    pub headers: Option<crate::catalog::types::HeaderMap>,
    /// Whether those headers already carry this identity's token (a
    /// `{identity:<named>}` reference), so no bearer header is added.
    pub carries_named: bool,
}

/// Placeholder key AI SDK packages receive instead of the identity token
/// (`AISDK.IDENTITY_KEY`); the port's bridge replaces it with the bearer
/// header before the request leaves.
pub const IDENTITY_KEY: &str = "opencode-identity-bearer";

/// Resolution dependencies (`ModelResolver.Dependencies`).
#[derive(Clone, Default)]
pub struct ResolveOptions {
    /// Package loader; defaults to [`NativePackages`].
    pub loader: Option<Arc<dyn PackageLoader>>,
    /// Environment lookup for `${VAR}` base URL placeholders; defaults to the process environment.
    pub env: Option<EnvFn>,
    /// Whether a route supports provider-native compaction; defaults to OpenAI Responses routes.
    pub native_compaction: Option<CompactionSupportFn>,
    /// AI SDK bridge for `aisdk:` packages (upstream `loadAISDK`); without it they are unsupported.
    pub aisdk: Option<Arc<dyn crate::aisdk::AiSdkBridge>>,
    /// Identity authentication prepared for this resolve (2.5.1); when set,
    /// the provider's own credential is not used.
    pub identity: Option<IdentityAuth>,
}

impl ResolveOptions {
    pub(super) fn env(&self, name: &str) -> Option<String> {
        match &self.env {
            Some(f) => f(name),
            None => std::env::var(name).ok(),
        }
    }
    pub(super) fn supports_native_compaction(&self, route: &Route) -> bool {
        match &self.native_compaction {
            Some(f) => f(route),
            None => route.protocol.id() == "openai-responses",
        }
    }
}

/// A resolved runtime model with its catalog identity.
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    /// Route-level model; its id is the provider API model id.
    pub language_model: LanguageModel,
    /// The provider definition.
    pub provider: ProviderInfo,
    /// The selected (effective) catalog model, before the variant overlay.
    pub model: ModelInfo,
    /// The requested variant id.
    pub variant: Option<String>,
    /// Effective compaction policy (`settings.compaction.type`); omitted means summary.
    pub compaction: Option<String>,
    /// Provider transport policy; omitted means HTTP.
    pub transport: Option<String>,
    /// WebSocket idle limit (`false` disables it).
    pub chunk_timeout: Option<HttpTimeout>,
    /// Prompt-cache settings from the provider and model (`settings.cache`); omitted keeps the provider defaults.
    pub cache: Option<Object>,
}

impl ResolvedModel {
    /// The prompt-cache TTL (`settings.cache.ttl`), when set.
    pub fn cache_ttl(&self) -> Option<&str> {
        self.cache.as_ref()?.get("ttl")?.as_str()
    }

    /// Selected catalog identity (durable records must use this, never the API model id).
    pub fn model_ref(&self) -> ModelRef {
        ModelRef {
            id: self.model.id.clone(),
            provider_id: self.model.provider_id.clone(),
            variant: self.variant.clone(),
        }
    }
    pub fn capabilities(&self) -> &Capabilities {
        &self.model.capabilities
    }
    pub fn cost(&self) -> &[Cost] {
        &self.model.cost
    }
    pub fn limit(&self) -> &Limit {
        &self.model.limit
    }
    pub fn context_limit(&self) -> i64 {
        self.model.limit.context
    }
    pub fn input_limit(&self) -> Option<i64> {
        self.model.limit.input
    }
    pub fn output_limit(&self) -> i64 {
        self.model.limit.output
    }
    /// The base cost entry (no tier), or the first entry.
    pub fn base_cost(&self) -> Option<&Cost> {
        self.model
            .cost
            .iter()
            .find(|c| c.tier.is_none())
            .or_else(|| self.model.cost.first())
    }
    /// Cost entry for a context size: the largest context tier whose size is exceeded, else the base.
    pub fn cost_for_context(&self, tokens: i64) -> Option<&Cost> {
        self.model
            .cost
            .iter()
            .filter(|c| c.tier.as_ref().map(|t| tokens > t.size).unwrap_or(false))
            .max_by_key(|c| c.tier.as_ref().map(|t| t.size).unwrap_or(0))
            .or_else(|| self.base_cost())
    }
}

impl ResolvedModel {
    /// Whether the model runs through the AI SDK bridge.
    pub fn is_aisdk(&self) -> bool {
        crate::aisdk::bridge_of(&self.language_model).is_some()
    }

    /// The eager part of resolution that needs I/O: for AI SDK packages, upstream's `AISDK.model`
    /// loads the package and constructs the language model while resolving
    /// (`ModelInitializationError` phase `init` on failure). A no-op for native packages.
    pub async fn initialize(&self) -> Result<(), ResolveError> {
        let Some((bridge, info)) = crate::aisdk::bridge_of(&self.language_model) else {
            return Ok(());
        };
        let package = self
            .model
            .package
            .clone()
            .unwrap_or_else(|| "unknown".into());
        bridge
            .load(info)
            .await
            .map_err(|detail| ResolveError::ModelInitialization {
                provider_id: self.model.provider_id.clone(),
                model_id: self.model.id.clone(),
                detail: detail.unwrap_or_else(|| format!("init failed for {package}")),
                package,
                phase: InitializationPhase::Init,
            })
    }
}
