//! GitHub Copilot catalog data: the live `/models` list (`packages/core/src/github-copilot/models.ts`)
//! and the provider/model transforms of the `opencode.provider.github.copilot` plugin
//! (`packages/core/src/plugin/provider/github-copilot.ts`).
//!
//! Every Copilot model runs on a native package (`routeFor`): Anthropic Messages at `<base>/v1`, OpenAI-compatible
//! Responses or Chat Completions at the API base. With a synced list the catalog is rebuilt from it, the endpoint
//! each model advertises picks the package, and the account's Auto pool adds the `auto` router model; without one
//! the models.dev package (or else the model id) picks it.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::json;

use super::registry::{CatalogPlugin, ModelEditor, ProviderEditor};
use super::types::{ModelInfo, merge_overlay};
use crate::json::Object;

mod decode;
mod models;

pub use decode::{decode_model, decode_snapshot, is_chat, usable};
pub use models::{Endpoint, Route, auto_model, build, derive, route_for};

#[cfg(test)]
use super::types::Limit;
#[cfg(test)]
use serde_json::Value;

pub const PROVIDER_ID: &str = "github-copilot";
/// The Copilot API base without a connection (`baseURL()`).
pub const DEFAULT_BASE_URL: &str = "https://api.githubcopilot.com";
/// Copilot's Auto model: Copilot's router picks the model that serves each session from the account's Auto pool.
pub const AUTO: &str = "auto";
/// `X-GitHub-Api-Version` of Copilot API requests.
pub const API_VERSION: &str = "2026-08-01";
/// The chat-only alias the model transform hides.
pub const CHAT_ALIAS: &str = "gpt-5-chat-latest";
/// The Copilot client's "small utility" models used for session titles.
pub const UTILITY_TITLE_MODELS: [&str; 1] = ["gpt-4o-mini"];

/// Token prices of one billing batch (`billing.token_prices`).
#[derive(Debug, Clone, PartialEq)]
pub struct Prices {
    pub batch_size: f64,
    pub cache_price: Option<f64>,
    pub cache_read_price: Option<f64>,
    pub input_price: f64,
    pub output_price: f64,
}

/// One usable entry of the `/models` answer (`RemoteModel` with output/prompt limits and tool support).
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteModel {
    pub model_picker_enabled: bool,
    /// The model Auto falls back to when routing fails.
    pub is_chat_fallback: Option<bool>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub supported_endpoints: Option<Vec<String>>,
    pub policy_state: Option<String>,
    /// `capabilities.type` (e.g. `"image"` for image-generation models, #72762).
    pub capability_type: Option<String>,
    /// `billing.auto_discount`: the model is in the account's Auto pool.
    pub auto_discount: Option<f64>,
    pub prices: Option<Prices>,
    pub family: String,
    pub max_context_window_tokens: Option<f64>,
    pub max_output_tokens: Option<f64>,
    pub max_prompt_tokens: Option<f64>,
    /// `limits.vision.supported_media_types`.
    pub vision_media_types: Option<Vec<String>>,
    pub adaptive_thinking: Option<bool>,
    pub max_thinking_budget: Option<f64>,
    pub reasoning_effort: Option<Vec<String>>,
    pub tool_calls: Option<bool>,
    pub vision: Option<bool>,
}

/// Usable remote models by id, in answer order (`CopilotModels.Snapshot`).
pub type Snapshot = IndexMap<String, RemoteModel>;

// ------------------------------------------------------------------------------------------------
// The catalog plugin
// ------------------------------------------------------------------------------------------------

/// The plugin's loaded state (`loaded` in github-copilot.ts): set from the active OAuth connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// API base of the connection: the account's `/copilot_internal/user` endpoint, else
    /// `copilotBaseURL(metadata)`.
    pub base_url: Option<String>,
    /// The OAuth refresh token (utility title requests).
    pub token: Option<String>,
    /// The synced `/models` list, when the fetch succeeded.
    pub models: Option<Arc<Snapshot>>,
    /// Key of the connection the list was fetched with (`sourceConnection`).
    pub connection: Option<String>,
}

/// The provider and model transforms of `opencode.provider.github.copilot`.
pub struct GithubCopilot {
    pub state: State,
    /// The endpoint saved with the active OAuth login (`copilotBaseURL(metadata)`). It serves requests until the
    /// first refresh reads the account's current one, so an Enterprise login doesn't send its token to the public
    /// host while that refresh is still running (2.3.0, #63146).
    pub login: Option<String>,
}

impl GithubCopilot {
    /// The login setting of the active credential (`credentialSettings`): OAuth logins only.
    pub fn login_base_url(
        credential: Option<&crate::credentials::CredentialValue>,
    ) -> Option<String> {
        match credential {
            Some(crate::credentials::CredentialValue::Oauth { metadata, .. }) => Some(
                crate::credentials::flows::copilot::copilot_base_url(metadata.as_ref()),
            ),
            _ => None,
        }
    }
}

impl CatalogPlugin for GithubCopilot {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let Some(record) = editor.get(PROVIDER_ID) else {
            return;
        };
        let base_url = self
            .state
            .base_url
            .clone()
            .or_else(|| self.login.clone())
            .unwrap_or_else(|| DEFAULT_BASE_URL.into());
        if let Some(models) = &self.state.models {
            let existing: Vec<ModelInfo> = record.models.values().cloned().collect();
            let mut derived = derive(&base_url, models, &existing);
            derived.extend(auto_model(&base_url, models));
            editor.add(
                record.provider.clone(),
                derived,
                self.state.connection.clone(),
            );
            return;
        }
        // Without the live model list, the models.dev package says which Copilot API serves each model:
        // Anthropic means Messages, OpenAI means Responses, and anything else falls back to the model ID.
        let ids: Vec<String> = record.models.keys().cloned().collect();
        for id in ids {
            editor.update_model(PROVIDER_ID, &id, |model| {
                let advertised = match model.package.as_deref() {
                    Some("@opencode/ai/providers/anthropic") => Some(Endpoint::Messages),
                    Some("@opencode/ai/providers/openai") => Some(Endpoint::Responses),
                    _ => None,
                };
                let route = route_for(&model.model_id, advertised, &base_url);
                model.package = Some(route.package.into());
                let mut overlay = Object::new();
                overlay.insert("baseURL".into(), json!(route.base_url));
                model.settings = merge_overlay(model.settings.as_ref(), Some(&overlay));
            });
        }
    }

    fn models(&mut self, editor: &mut ModelEditor<'_>) {
        // This chat-only alias conflicts with the Copilot GPT-5 Responses route.
        if editor.get(PROVIDER_ID, CHAT_ALIAS).is_some() {
            editor.update(PROVIDER_ID, CHAT_ALIAS, |model| model.enabled = false);
        }
    }
}

#[cfg(test)]
mod tests;
