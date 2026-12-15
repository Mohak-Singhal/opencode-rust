//! Provider/model fold editors, access gating, and effective-model merge
//! (split from `registry` for size; re-exported by `registry`).

use indexmap::IndexMap;
use std::collections::HashMap;

use super::super::models_dev::VoiceEntry;
use super::super::native::{rewrite_model, rewrite_provider};
use super::super::types::{
    Activation, ModelInfo, ProviderInfo, merge_headers, merge_overlay, model_settings,
};

use super::{ProviderRecord, index};

/// Provider fold editor (`Provider.Editor`).
#[derive(Debug, Default, Clone)]
pub struct ProviderEditor {
    pub(super) records: IndexMap<String, ProviderRecord>,
}

impl ProviderEditor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list(&self) -> impl Iterator<Item = &ProviderRecord> {
        self.records.values()
    }

    pub fn ids(&self) -> Vec<String> {
        self.records.keys().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<&ProviderRecord> {
        self.records.get(id)
    }

    /// Replace a definition (keeps the provider's position when it already exists).
    pub fn add(
        &mut self,
        mut info: ProviderInfo,
        models: Vec<ModelInfo>,
        source_connection: Option<String>,
    ) {
        let id = info.id.clone();
        // OpenCode Go uses the OpenCode account connection. models.dev normally assigns each provider its own
        // integration id, so fold Go's default identity onto OpenCode before availability is evaluated.
        if id == "opencode-go" && info.integration_id.as_deref() == Some("opencode-go") {
            info.integration_id = Some("opencode".into());
        }
        let models = index(&id, models);
        self.records.insert(
            id,
            ProviderRecord {
                provider: info,
                models,
                voices: vec![],
                source_connection,
            },
        );
    }

    /// Set a provider's voice models (the models.dev plugin's `voices`).
    pub fn set_voices(&mut self, id: &str, voices: Vec<VoiceEntry>) {
        self.entry(id).voices = voices;
    }

    fn entry(&mut self, id: &str) -> &mut ProviderRecord {
        self.records
            .entry(id.to_string())
            .or_insert_with(|| ProviderRecord::empty(id))
    }

    /// Edit (or create) a provider; AI SDK packages are rewritten to native packages on write.
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut ProviderInfo)) {
        let record = self.entry(id);
        f(&mut record.provider);
        record.provider.id = id.to_string();
        rewrite_provider(&mut record.provider);
    }

    pub fn remove(&mut self, id: &str) {
        self.records.shift_remove(id);
    }

    pub fn set_models(&mut self, id: &str, models: Vec<ModelInfo>) {
        let models = index(id, models);
        self.entry(id).models = models;
    }

    /// Edit (or create from `Model.Info.default`) a model definition.
    pub fn update_model(
        &mut self,
        provider_id: &str,
        model_id: &str,
        f: impl FnOnce(&mut ModelInfo),
    ) {
        let record = self.entry(provider_id);
        let mut model = record
            .models
            .get(model_id)
            .cloned()
            .unwrap_or_else(|| ModelInfo::default_for(provider_id, model_id));
        f(&mut model);
        model.id = model_id.to_string();
        model.provider_id = provider_id.to_string();
        rewrite_model(&mut model, Some(&record.provider));
        record.models.insert(model_id.to_string(), model);
    }

    pub fn remove_model(&mut self, provider_id: &str, model_id: &str) {
        if let Some(record) = self.records.get_mut(provider_id) {
            record.models.shift_remove(model_id);
        }
    }

    pub fn into_records(self) -> IndexMap<String, ProviderRecord> {
        self.records
    }
}

/// Model fold editor (`Model.Editor`): edits only models of available providers.
pub struct ModelEditor<'a> {
    pub(super) models: IndexMap<String, IndexMap<String, ModelInfo>>,
    pub(super) default_model: Option<(String, String)>,
    pub(super) records: &'a IndexMap<String, ProviderRecord>,
}

impl<'a> ModelEditor<'a> {
    /// Model ids (including disabled candidates) of one or every available provider.
    pub fn list(&self, provider_id: Option<&str>) -> Vec<(String, String)> {
        let mut out = vec![];
        for (pid, models) in &self.models {
            if provider_id.map(|p| p != pid).unwrap_or(false) {
                continue;
            }
            for mid in models.keys() {
                out.push((pid.clone(), mid.clone()));
            }
        }
        out
    }

    pub fn get(&self, provider_id: &str, model_id: &str) -> Option<&ModelInfo> {
        self.models.get(provider_id).and_then(|m| m.get(model_id))
    }

    /// Edit (or create) a model of an available provider; no-op for unavailable providers.
    pub fn update(&mut self, provider_id: &str, model_id: &str, f: impl FnOnce(&mut ModelInfo)) {
        let provider = self.records.get(provider_id).map(|r| &r.provider);
        let Some(models) = self.models.get_mut(provider_id) else {
            return;
        };
        let mut model = models
            .get(model_id)
            .cloned()
            .unwrap_or_else(|| ModelInfo::default_for(provider_id, model_id));
        f(&mut model);
        model.id = model_id.to_string();
        model.provider_id = provider_id.to_string();
        rewrite_model(&mut model, provider);
        models.insert(model_id.to_string(), model);
    }

    pub fn remove(&mut self, provider_id: &str, model_id: &str) {
        if let Some(models) = self.models.get_mut(provider_id) {
            models.shift_remove(model_id);
        }
    }

    pub fn default_model(&self) -> Option<&(String, String)> {
        self.default_model.as_ref()
    }

    pub fn set_default(&mut self, provider_id: &str, model_id: &str) {
        self.default_model = Some((provider_id.to_string(), model_id.to_string()));
    }

    /// Read-only provider definitions, including inactive providers.
    pub fn provider(&self, id: &str) -> Option<&ProviderRecord> {
        self.records.get(id)
    }

    pub fn providers(&self) -> impl Iterator<Item = &ProviderRecord> {
        self.records.values()
    }
}

/// A catalog plugin: a provider fold step and/or a model fold step (state may flow between them).
pub trait CatalogPlugin {
    fn providers(&mut self, _editor: &mut ProviderEditor) {}
    fn models(&mut self, _editor: &mut ModelEditor<'_>) {}
}

/// Integration access used for provider availability: registered integrations and their connection
/// keys (the active connection first).
#[derive(Debug, Clone, Default)]
pub struct Access {
    integrations: HashMap<String, Vec<String>>,
}

impl Access {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an integration with its connection keys (empty when not connected).
    pub fn integration(mut self, id: impl Into<String>, connections: Vec<String>) -> Self {
        self.integrations.insert(id.into(), connections);
        self
    }

    pub fn set(&mut self, id: impl Into<String>, connections: Vec<String>) {
        self.integrations.insert(id.into(), connections);
    }

    pub fn connections(&self, id: &str) -> Option<&Vec<String>> {
        self.integrations.get(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &String> {
        self.integrations.keys()
    }
}

/// Provider availability (`provider.ts:713-726`).
pub fn is_available(record: &ProviderRecord, access: &Access) -> bool {
    if record.provider.activation == Activation::Disabled {
        return false;
    }
    let integration_id = record
        .provider
        .integration_id
        .as_deref()
        .unwrap_or(&record.provider.id);
    let integration = access.connections(integration_id);
    if let Some(source) = &record.source_connection
        && integration.and_then(|c| c.first()) != Some(source)
    {
        return false;
    }
    if record.provider.activation == Activation::Enabled {
        return true;
    }
    if integration.map(|c| !c.is_empty()).unwrap_or(false) {
        return true;
    }
    record.provider.integration_id.is_none() && integration.is_none()
}

/// Effective model: the model overlaid on its provider (`model.ts:191-215`).
pub fn effective_model(mut value: ModelInfo, provider: Option<&ProviderInfo>) -> ModelInfo {
    let Some(provider) = provider else {
        return value;
    };
    if let Some(canonical) = provider.canonical.clone() {
        value.canonical = Some(canonical);
    }
    if value.package.is_none() {
        value.package = Some(provider.package.clone());
    }
    if let Some(base) = provider.compatibility.as_ref() {
        value.compatibility = Some(base.merged(&value.compatibility.clone().unwrap_or_default()));
    }
    value.settings = merge_overlay(
        model_settings(provider.settings.as_ref()).as_ref(),
        model_settings(value.settings.as_ref()).as_ref(),
    );
    value.headers = merge_headers(provider.headers.as_ref(), value.headers.as_ref());
    value.body = merge_overlay(provider.body.as_ref(), value.body.as_ref());
    value
}

/// Small model family priority.
pub const SMALL_MODEL_FAMILIES: &[&str] = &[
    "gpt-luna",
    "gemini-flash-lite",
    "gemini-flash",
    "claude-haiku",
];
