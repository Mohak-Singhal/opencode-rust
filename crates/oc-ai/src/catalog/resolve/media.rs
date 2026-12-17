//! Resolution of image, decision and video models from catalog packages.

use super::api_key::{has_configured_auth, uses_api_key_auth};
use super::error::{InitializationPhase, ResolveError};
use super::model::{native_credential_settings, prepare_provider_settings, with_variant};
use super::runtime::{NativePackages, PackageLoader, ResolveOptions};
use crate::catalog::types::{
    Activation, ModelInfo, ProviderInfo, headers_to_object, is_aisdk, merge_overlay,
    model_settings, native_settings, omit, package_name,
};
use crate::credentials::CredentialValue;
use crate::error::ProviderConfigurationError;
use crate::json::Object;
use crate::types::HttpOptions;
use serde_json::Value;
use std::sync::Arc;

/// The model types a media resolution serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Image,
    Decision,
    Video,
    Speech,
    Transcription,
}

impl MediaType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Decision => "decision",
            Self::Video => "video",
            Self::Speech => "speech",
            Self::Transcription => "transcription",
        }
    }
}

/// A resolved image, decision, video, speech, or transcription model.
#[derive(Debug, Clone)]
pub enum MediaModel {
    Image(crate::image::ImageModel),
    Decision(crate::decision::DecisionModel),
    Video(crate::video::VideoModel),
    Speech(crate::speech::SpeechModel),
    Transcription(crate::transcription::TranscriptionModel),
}

/// `loadCatalogPackage` + `fromCatalogMedia`: build an image or decision model from its catalog package. The
/// entrypoint (`providers/<P>/images`) exports the same `model(modelID, settings)` as chat; a package that returns
/// another kind of model cannot serve this type.
pub fn from_catalog_media(
    model: &ModelInfo,
    kind: MediaType,
    credential: Option<&CredentialValue>,
    options: &ResolveOptions,
) -> Result<MediaModel, ResolveError> {
    let mut resolved = model.clone();
    if resolved.settings.as_ref().and_then(|s| s.get("apiKey"))
        == Some(&Value::String(String::new()))
        && let Some(settings) = resolved.settings.as_mut()
    {
        settings.shift_remove("apiKey");
    }
    let package = resolved.package.clone().unwrap_or_default();
    let unsupported = || ResolveError::UnsupportedPackage {
        provider_id: resolved.provider_id.clone(),
        model_id: resolved.id.clone(),
        package: resolved.package.clone().unwrap_or_else(|| "unknown".into()),
    };
    let specifier = package_name(&package);
    if specifier.is_empty() || is_aisdk(Some(&package)) {
        return Err(unsupported());
    }
    let configured = resolved.settings.clone().unwrap_or_default();
    let mapped = prepare_provider_settings(&resolved, native_settings(&configured), options)?;
    let loader: Arc<dyn PackageLoader> = options
        .loader
        .clone()
        .unwrap_or_else(|| Arc::new(NativePackages));
    // The image and decision entrypoints are bundled too (`CATALOG_PACKAGES`); chat resolution does not load them.
    if !loader.has(&specifier)
        && !crate::catalog::types::CATALOG_PACKAGES.contains(&specifier.as_str())
    {
        return Err(ResolveError::ModelInitialization {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.id.clone(),
            package: package.clone(),
            phase: InitializationPhase::Load,
            detail: format!("Provider package {specifier} is not installed"),
        });
    }
    let mut settings = if credential.is_some() {
        omit(&mapped, &["accessToken", "apiKey", "authToken"])
    } else {
        mapped
    };
    if let Some(canonical) = &resolved.canonical {
        settings.insert("provider".into(), Value::String(canonical.clone()));
    }
    for (k, v) in native_credential_settings(&resolved.provider_id, &specifier, credential) {
        settings.insert(k, v);
    }
    if let Some(headers) = &resolved.headers {
        settings.insert("headers".into(), Value::Object(headers_to_object(headers)));
    }
    if let Some(body) = &resolved.body {
        settings.insert("body".into(), Value::Object(body.clone()));
    }
    let construction = |cause: ProviderConfigurationError| ResolveError::ModelConfiguration {
        provider_id: resolved.provider_id.clone(),
        model_id: resolved.id.clone(),
        package: if package.is_empty() {
            "unknown".into()
        } else {
            package.clone()
        },
        detail: cause.message,
    };
    // The provider's timeouts and client certificate ride on the model's HTTP options (2.4.1: timeouts apply to every
    // request of the model). The submit (and a protocol's prepare POST) presents the certificate, polls and downloads
    // don't.
    let tls = crate::types::ClientTls::from_settings(configured.get("tls"));
    let provider_timeouts = crate::catalog::types::timeouts(&configured);
    let with_tls = |http: Option<HttpOptions>| {
        let overlay = HttpOptions {
            tls: tls.clone(),
            ..provider_timeouts.clone()
        };
        HttpOptions::merge(&[http.as_ref(), Some(&overlay)])
    };
    match kind {
        MediaType::Image => {
            match crate::providers::media::image_model(&specifier, &resolved.model_id, &settings) {
                Some(built) => {
                    let mut model = built.map_err(construction)?;
                    model.http = with_tls(model.http.take());
                    Ok(MediaModel::Image(model))
                }
                None => Err(unsupported()),
            }
        }
        MediaType::Decision => {
            match crate::providers::media::decision_model(&specifier, &resolved.model_id, &settings)
            {
                Some(built) => {
                    let mut model = built.map_err(construction)?;
                    // Catalog and config compatibility tell a decision route how its host takes media, as chat does.
                    if let Some(media_input) = resolved
                        .compatibility
                        .as_ref()
                        .and_then(|c| c.media_input.clone())
                    {
                        model.media_input = Some(media_input);
                    }
                    model.http = with_tls(model.http.take());
                    Ok(MediaModel::Decision(model))
                }
                None => Err(unsupported()),
            }
        }
        MediaType::Video => {
            match crate::providers::media::video_model(&specifier, &resolved.model_id, &settings) {
                Some(built) => {
                    let mut model = built.map_err(construction)?;
                    model.http = with_tls(model.http.take());
                    Ok(MediaModel::Video(model))
                }
                None => Err(unsupported()),
            }
        }
        MediaType::Speech => {
            match crate::providers::media::speech_model(&specifier, &resolved.model_id, &settings) {
                Some(built) => {
                    let mut model = built.map_err(construction)?;
                    model.http = with_tls(model.http.take());
                    Ok(MediaModel::Speech(model))
                }
                None => Err(unsupported()),
            }
        }
        MediaType::Transcription => {
            match crate::providers::media::transcription_model(
                &specifier,
                &resolved.model_id,
                &settings,
            ) {
                Some(built) => {
                    let mut model = built.map_err(construction)?;
                    model.http = with_tls(model.http.take());
                    Ok(MediaModel::Transcription(model))
                }
                None => Err(unsupported()),
            }
        }
    }
}

/// `ModelResolver.resolveImage` / `resolveDecision` for a selected model of that type: the variant overlay and the
/// provider settings, then [`from_catalog_media`].
pub fn resolve_media(
    provider: Option<&ProviderInfo>,
    selected: &ModelInfo,
    kind: MediaType,
    variant: Option<&str>,
    credential: Option<&CredentialValue>,
    options: &ResolveOptions,
) -> Result<MediaModel, ResolveError> {
    let selected_variant = with_variant(selected, variant)?;
    let mut runtime_info = selected_variant.clone();
    runtime_info.settings = merge_overlay(
        provider.and_then(|p| p.settings.as_ref()),
        model_settings(selected_variant.settings.as_ref()).as_ref(),
    );
    // Same no-key rule as chat in `resolve_model`. A built image or decision model can't have its auth swapped like
    // chat, so the package gets `apiKey: false` up front and builds the model without auth.
    let keyless = provider
        .map(|p| p.activation == Activation::Enabled)
        .unwrap_or(false)
        && credential.is_none()
        && !has_configured_auth(&runtime_info)
        && uses_api_key_auth(runtime_info.package.as_deref());
    if keyless {
        runtime_info
            .settings
            .get_or_insert_with(Object::new)
            .insert("apiKey".into(), Value::Bool(false));
    }
    from_catalog_media(&runtime_info, kind, credential, options)
}
