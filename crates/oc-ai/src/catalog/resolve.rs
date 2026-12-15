//! Catalog model → runtime [`LanguageModel`] (`packages/core/src/model-resolver.ts`).

use super::registry::Catalog;
use crate::catalog::types::{
    Activation, ModelInfo, ProviderInfo, merge_overlay, model_settings, timeout,
};
use crate::credentials::CredentialValue;
use crate::route::auth;
use serde_json::Value;

mod api_key;
mod error;
mod media;
mod model;
mod runtime;

pub use api_key::{has_configured_auth, uses_api_key_auth};
pub use error::{InitializationPhase, ResolveError};
pub use media::{MediaModel, MediaType, from_catalog_media, resolve_media};
pub use model::{from_catalog_model, native_credential_settings, with_variant};
pub use runtime::{
    CompactionSupportFn, EnvFn, IDENTITY_KEY, IdentityAuth, NativePackages, PackageLoader,
    ResolveOptions, ResolvedModel,
};

impl Catalog {
    /// `ModelResolver.resolve` selection: the requested model, else the default model with a package,
    /// else the newest available text model with a package.
    pub fn select(&self, requested: Option<(&str, &str)>) -> Option<&ModelInfo> {
        if let Some((provider_id, model_id)) = requested {
            return self.model(provider_id, model_id);
        }
        match self.default_model() {
            Some(model) if model.has_package() => Some(model),
            _ => self
                .available_models()
                .into_iter()
                .find(|m| m.has_package() && m.supports_text()),
        }
    }

    /// Resolve a catalog model into a runtime model with the native packages.
    pub fn resolve(
        &self,
        provider_id: &str,
        model_id: &str,
        variant: Option<&str>,
        credential: Option<&CredentialValue>,
    ) -> Result<ResolvedModel, ResolveError> {
        self.resolve_with(
            provider_id,
            model_id,
            variant,
            credential,
            &ResolveOptions::default(),
        )
    }

    pub fn resolve_with(
        &self,
        provider_id: &str,
        model_id: &str,
        variant: Option<&str>,
        credential: Option<&CredentialValue>,
        options: &ResolveOptions,
    ) -> Result<ResolvedModel, ResolveError> {
        let selected =
            self.model(provider_id, model_id)
                .ok_or_else(|| ResolveError::ModelNotFound {
                    provider_id: provider_id.to_string(),
                    model_id: model_id.to_string(),
                })?;
        resolve_model(
            self.provider(&selected.provider_id),
            selected,
            variant,
            credential,
            options,
        )
    }
}

/// `ModelResolver.resolveModel` for a selected effective model and its provider definition.
pub fn resolve_model(
    provider: Option<&ProviderInfo>,
    selected: &ModelInfo,
    variant: Option<&str>,
    credential: Option<&CredentialValue>,
    options: &ResolveOptions,
) -> Result<ResolvedModel, ResolveError> {
    let selected_variant = with_variant(selected, variant)?;
    let mut runtime_info = selected_variant.clone();
    runtime_info.settings = merge_overlay(
        provider.and_then(|p| p.settings.as_ref()),
        model_settings(selected_variant.settings.as_ref()).as_ref(),
    );
    // An identity the provider names replaces its configured key (2.5.1): the
    // token arrives prepared (headers expanded, credential already dropped by
    // the caller). A header that already carries the token replaces the
    // bearer header; AI SDK packages get a placeholder their transport removes.
    let credential = if let Some(identity) = &options.identity {
        if let Some(headers) = &identity.headers {
            runtime_info.headers = Some(headers.clone());
        }
        if !identity.carries_named {
            let mut headers = runtime_info.headers.take().unwrap_or_default();
            headers.retain(|k, _| !k.eq_ignore_ascii_case("authorization"));
            headers.insert(
                "Authorization".to_string(),
                format!("Bearer {}", identity.token),
            );
            runtime_info.headers = Some(headers);
        }
        let mut settings = runtime_info.settings.take().unwrap_or_default();
        for key in ["apiKey", "authToken", "accessToken"] {
            settings.shift_remove(key);
        }
        let package = runtime_info
            .package
            .clone()
            .or_else(|| provider.map(|p| p.package.clone()));
        settings.insert(
            "apiKey".into(),
            if crate::catalog::types::is_aisdk(package.as_deref()) {
                serde_json::json!(IDENTITY_KEY)
            } else {
                serde_json::Value::Bool(false)
            },
        );
        runtime_info.settings = Some(settings);
        None
    } else {
        credential
    };
    let model = from_catalog_model(&runtime_info, credential, options)?;
    let keyless = provider
        .map(|p| p.activation == Activation::Enabled)
        .unwrap_or(false)
        && credential.is_none()
        && !has_configured_auth(&runtime_info)
        && uses_api_key_auth(runtime_info.package.as_deref());
    let language_model = if keyless {
        model.map_route(|route| route.auth(auth::none()))
    } else {
        model
    };
    Ok(ResolvedModel {
        language_model,
        provider: provider
            .cloned()
            .unwrap_or_else(|| ProviderInfo::empty(&selected.provider_id)),
        model: selected.clone(),
        variant: variant.map(String::from),
        compaction: runtime_info
            .settings
            .as_ref()
            .and_then(|s| s.get("compaction"))
            .and_then(|c| c.get("type"))
            .and_then(Value::as_str)
            .map(String::from),
        // The WebSocket transport can't present a client certificate, so `tls` keeps the model on HTTP.
        transport: match provider {
            Some(p) if crate::types::ClientTls::from_settings(p.setting("tls")).is_some() => {
                Some("http".into())
            }
            p => p.and_then(|p| p.transport()).map(String::from),
        },
        chunk_timeout: timeout(provider.and_then(|p| p.setting("chunkTimeout"))),
        cache: runtime_info
            .settings
            .as_ref()
            .and_then(|s| s.get("cache"))
            .and_then(Value::as_object)
            .cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::types::{
        Capabilities, Limit, ModelInfo, ModelStatus, ModelTime, ProviderInfo,
    };
    use crate::json::Object;
    use serde_json::json;

    fn model() -> ModelInfo {
        ModelInfo {
            id: "m1".into(),
            model_id: "m1".into(),
            provider_id: "acme-gateway".into(),
            canonical: None,
            kind: None,
            family: None,
            name: "M1".into(),
            compatibility: None,
            package: Some("@opencode/ai/providers/openai-compatible".into()),
            settings: None,
            headers: None,
            body: None,
            capabilities: Capabilities::default(),
            variants: vec![],
            experimental: None,
            time: ModelTime::default(),
            cost: vec![],
            status: ModelStatus::Active,
            enabled: true,
            limit: Limit::default(),
        }
    }

    #[test]
    fn identity_auth_replaces_key_with_bearer() {
        let mut settings = Object::new();
        settings.insert("baseURL".into(), json!("https://gw.example.com/v1"));
        settings.insert("apiKey".into(), json!("configured-key"));
        let mut provider = ProviderInfo::empty("acme-gateway");
        provider.package = "@opencode/ai/providers/openai-compatible".into();
        provider.settings = Some(settings);
        let options = ResolveOptions {
            identity: Some(IdentityAuth {
                named: "acme".into(),
                token: "tok-123".into(),
                headers: None,
                carries_named: false,
            }),
            ..ResolveOptions::default()
        };
        let resolved = resolve_model(Some(&provider), &model(), None, None, &options)
            .expect("resolves with identity");
        let headers = resolved
            .language_model
            .route
            .defaults
            .http
            .as_ref()
            .and_then(|h| h.headers.clone())
            .unwrap_or_default();
        let authorization = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .map(|(_, v)| v.as_str());
        assert_eq!(
            authorization,
            Some("Bearer tok-123"),
            "headers: {headers:?}"
        );
    }
}
