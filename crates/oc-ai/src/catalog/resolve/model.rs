//! Building the runtime model of a catalog model: variants, provider settings and native credentials.

use super::error::{InitializationPhase, ResolveError};
use super::runtime::{NativePackages, PackageLoader, ResolveOptions};
use crate::catalog::types::{
    ModelInfo, encoding, headers_to_object, is_aisdk, merge_headers, merge_overlay, model_settings,
    native_settings, omit, package_name, timeouts,
};
use crate::credentials::CredentialValue;
use crate::json::Object;
use crate::route::LanguageModel;
use crate::types::{HttpOptions, ModelDefaults};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::sync::Arc;

/// `withVariant`: overlay a variant (`"default"` = none) onto the model.
pub fn with_variant(model: &ModelInfo, variant: Option<&str>) -> Result<ModelInfo, ResolveError> {
    let id = variant.filter(|v| *v != "default");
    let Some(id) = id else {
        return Ok(model.clone());
    };
    let Some(selected) = model.variants.iter().find(|v| v.id == id) else {
        return Err(ResolveError::VariantUnavailable {
            provider_id: model.provider_id.clone(),
            model_id: model.id.clone(),
            variant: id.to_string(),
        });
    };
    let mut out = model.clone();
    // Config accepts unknown variant keys, so `cache` is dropped here too; a variant can't change the prompt cache.
    let settings = selected.settings.as_ref().map(|s| omit(s, &["cache"]));
    out.settings = merge_overlay(
        model.settings.as_ref(),
        model_settings(settings.as_ref()).as_ref(),
    );
    out.headers = merge_headers(model.headers.as_ref(), selected.headers.as_ref());
    out.body = merge_overlay(model.body.as_ref(), selected.body.as_ref());
    Ok(out)
}

static PLACEHOLDER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\$\{([^}]+)\}").expect("constant regex pattern is valid"));

fn unresolved(model: &ModelInfo, base_url: &str) -> Option<ResolveError> {
    let mut variables: Vec<String> = vec![];
    for capture in PLACEHOLDER.captures_iter(base_url) {
        let name = capture[1].to_string();
        if !variables.contains(&name) {
            variables.push(name);
        }
    }
    if variables.is_empty() {
        return None;
    }
    Some(ResolveError::UnresolvedProviderVariables {
        provider_id: model.provider_id.clone(),
        model_id: model.id.clone(),
        variables,
    })
}

/// Replace `${VAR}` in `baseURL` from the environment; unresolved placeholders fail. Catalog Bedrock URLs are
/// model settings while `region` is a provider setting, so `${AWS_REGION}` takes a string `region` setting first.
pub(super) fn prepare_provider_settings(
    model: &ModelInfo,
    mut settings: Object,
    options: &ResolveOptions,
) -> Result<Object, ResolveError> {
    let Some(base_url) = settings
        .get("baseURL")
        .and_then(Value::as_str)
        .map(String::from)
    else {
        return Ok(settings);
    };
    if !base_url.contains("${") {
        return Ok(settings);
    }
    let region = settings
        .get("region")
        .and_then(Value::as_str)
        .map(String::from);
    let prepared = PLACEHOLDER
        .replace_all(&base_url, |c: &regex::Captures<'_>| {
            let value = if &c[1] == "AWS_REGION" && region.is_some() {
                region.clone()
            } else {
                options.env(&c[1])
            };
            value.unwrap_or_else(|| c[0].to_string())
        })
        .into_owned();
    if let Some(failure) = unresolved(model, &prepared) {
        return Err(failure);
    }
    if prepared != base_url {
        settings.insert("baseURL".into(), Value::String(prepared));
    }
    Ok(settings)
}

fn token_settings(specifier: &str, token: &str) -> Object {
    let key = if specifier == "@opencode/ai/providers/anthropic"
        || specifier == "@opencode/ai/providers/anthropic-compatible"
    {
        "authToken"
    } else if specifier == "@opencode/ai/providers/google-vertex"
        || specifier.starts_with("@opencode/ai/providers/google-vertex/")
    {
        "accessToken"
    } else {
        "apiKey"
    };
    let mut o = Object::new();
    o.insert(key.into(), Value::String(token.into()));
    o
}

/// Credential → package settings (`nativeCredentialSettings`).
pub fn native_credential_settings(
    provider_id: &str,
    specifier: &str,
    credential: Option<&CredentialValue>,
) -> Object {
    match credential {
        None => Object::new(),
        Some(CredentialValue::Key { key, .. }) => {
            let mut o = Object::new();
            o.insert("apiKey".into(), Value::String(key.clone()));
            o
        }
        Some(CredentialValue::Oauth { access, .. }) => token_settings(specifier, access),
        Some(CredentialValue::External { .. }) => {
            if specifier.starts_with("@opencode/ai/providers/amazon-bedrock") {
                let mut o = Object::new();
                o.insert("auth".into(), Value::String("sigv4".into()));
                return o;
            }
            if provider_id == "azure" {
                return token_settings(specifier, "azure-cli");
            }
            Object::new()
        }
    }
}

/// `fromCatalogModel`: build the runtime model for an effective catalog model (provider settings merged).
pub fn from_catalog_model(
    model: &ModelInfo,
    credential: Option<&CredentialValue>,
    options: &ResolveOptions,
) -> Result<LanguageModel, ResolveError> {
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
    // Credential metadata never reaches packages: the provider plugins project the login settings they need
    // (`transforms::CredentialLogins`).
    let configured = resolved.settings.clone().unwrap_or_default();
    if is_aisdk(Some(&package)) {
        let Some(bridge) = options.aisdk.clone() else {
            return Err(ResolveError::AisdkPackage {
                provider_id: resolved.provider_id.clone(),
                model_id: resolved.id.clone(),
                package,
            });
        };
        let overlay = native_credential_settings(&resolved.provider_id, &package, credential);
        let merged = merge_overlay(resolved.settings.as_ref(), Some(&overlay)).unwrap_or_default();
        let mut info = resolved.clone();
        info.settings = Some(prepare_provider_settings(&resolved, merged, options)?);
        let runtime = crate::aisdk::language_model(&info, bridge);
        // The AI SDK route has no provider compaction operations.
        let native = resolved
            .settings
            .as_ref()
            .and_then(|s| s.get("compaction"))
            .and_then(|c| c.get("type"))
            .and_then(Value::as_str)
            == Some("native");
        if native {
            return Err(ResolveError::UnsupportedCompaction {
                provider_id: resolved.provider_id.clone(),
                model_id: resolved.id.clone(),
                route: runtime.route.id.clone(),
            });
        }
        return Ok(runtime);
    }
    let specifier = package_name(&package);
    if specifier.is_empty() {
        return Err(unsupported());
    }
    let mapped = prepare_provider_settings(&resolved, native_settings(&configured), options)?;
    let loader: Arc<dyn PackageLoader> = options
        .loader
        .clone()
        .unwrap_or_else(|| Arc::new(NativePackages));
    if !loader.has(&specifier) {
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
    let runtime = loader
        .model(&specifier, &resolved.model_id, &settings)
        .map_err(|cause| ResolveError::ModelConfiguration {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.id.clone(),
            package: if package.is_empty() {
                "unknown".into()
            } else {
                package.clone()
            },
            detail: cause.message,
        })?;
    let provider = resolved
        .canonical
        .clone()
        .unwrap_or_else(|| resolved.provider_id.clone());
    let mut runtime = runtime.with_provider(&provider);
    runtime.temperature = resolved.capabilities.temperature;
    runtime.top_p = resolved.capabilities.top_p;
    runtime.top_k = resolved.capabilities.top_k;
    let formats = resolved.capabilities.freeform.clone();
    let updates = resolved.capabilities.updates.clone();
    runtime = runtime.map_route(|mut route| {
        route.freeform_formats = formats;
        if let Some(updates) = updates {
            route.tool_updates = updates
                .into_iter()
                .filter(|kind| matches!(kind.as_str(), "add" | "remove" | "replace"))
                .collect();
        }
        route
    });
    if let Some(compatibility) = &resolved.compatibility {
        runtime = runtime.with_compatibility(compatibility.clone());
    }
    let defaults = runtime.defaults.clone().unwrap_or_default();
    // Timeouts and body encoding are transport policy, so they land on the route's HTTP defaults
    // instead of package settings.
    let transport = HttpOptions {
        encoding: encoding(&configured),
        tls: crate::types::ClientTls::from_settings(configured.get("tls")),
        ..timeouts(&configured)
    };
    let http = HttpOptions::merge(&[defaults.http.as_ref(), Some(&transport)]);
    let runtime = runtime.with_defaults(ModelDefaults { http, ..defaults });

    if let Some(base_url) = runtime.route.endpoint.base_url.as_deref()
        && let Some(failure) = unresolved(&resolved, base_url)
    {
        return Err(failure);
    }
    let native = resolved
        .settings
        .as_ref()
        .and_then(|s| s.get("compaction"))
        .and_then(|c| c.get("type"))
        .and_then(Value::as_str)
        == Some("native");
    if native && !options.supports_native_compaction(&runtime.route) {
        return Err(ResolveError::UnsupportedCompaction {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.id.clone(),
            route: runtime.route.id.clone(),
        });
    }
    Ok(runtime)
}
