//! Per-model protocol routing: which AI SDK package, protocol and base URL a catalog model resolves to.

use super::decode::{SourceApi, SourceModel, d_api};
use crate::catalog::native::{NativeContext, native};
use crate::catalog::types::{CATALOG_PACKAGES, aisdk, package_name};
use crate::types::{Compatibility, FreeformFormat};
use indexmap::{IndexMap, IndexSet};

#[derive(Debug, Clone)]
pub(super) struct Route {
    pub(super) protocol: String,
    pub(super) package: String,
    pub(super) freeform: Option<Vec<FreeformFormat>>,
    pub(super) base_url: Option<String>,
    pub(super) compatibility: Option<Compatibility>,
}

/// These packages build their URL from provider settings (region, resource, account, project…), which
/// only happens when no baseURL is set. The catalog's URL for them is a template or SDK default.
pub const BUILDS_OWN_URL: &[&str] = &[
    "@opencode/ai/providers/amazon-bedrock",
    "@opencode/ai/providers/azure/chat",
    "@opencode/ai/providers/azure/images",
    "@opencode/ai/providers/azure/messages",
    "@opencode/ai/providers/azure/responses",
    "@opencode/ai/providers/cloudflare-ai-gateway",
    "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
    "@opencode/ai/providers/cloudflare-workers-ai",
    "@opencode/ai/providers/cloudflare-workers-ai/decisions",
    "@opencode/ai/providers/cloudflare-workers-ai/images",
    "@opencode/ai/providers/google-vertex/gemini",
    "@opencode/ai/providers/google-vertex/images",
    "@opencode/ai/providers/google-vertex/messages",
    "aisdk:@jerome-benoit/sap-ai-provider-v2",
    "aisdk:watsonx-ai-provider",
];

/// Compatible packages are told the real host, so requests and saved provider state carry its ID.
pub(super) const COMPATIBLE: &[&str] = &[
    "@opencode/ai/providers/openai-compatible",
    "@opencode/ai/providers/anthropic-compatible",
];

/// `loadable`: newer catalogs may name `@opencode/ai` entrypoints that older builds don't ship, so those
/// count as no package.
fn loadable(opencodeai: Option<&str>, unknown: &mut IndexSet<String>) -> Option<String> {
    let opencodeai = opencodeai?;
    let name = package_name(opencodeai);
    if !name.starts_with("@opencode/ai/") || CATALOG_PACKAGES.contains(&name.as_str()) {
        return Some(opencodeai.to_string());
    }
    unknown.insert(name);
    None
}

fn truthy(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|v| !v.is_empty())
}

/// `route(providerID, model)`: a chat model uses its first API with a package. Other types (image,
/// decision…) only run through the opencode entrypoint for their type (`providers/<P>/images`) that this
/// build can load, and are skipped without one.
pub(super) fn route(
    provider_id: &str,
    model: &SourceModel,
    unknown: &mut IndexSet<String>,
    recommended: bool,
) -> Option<Route> {
    let apis: Vec<(String, SourceApi, Option<String>)> = model
        .api
        .iter()
        .filter_map(|(protocol, value)| d_api(value).map(|api| (protocol.clone(), api)))
        .map(|(protocol, api)| {
            let opencodeai = loadable(api.opencodeai.as_deref(), unknown);
            (protocol, api, opencodeai)
        })
        .collect();
    if model.kind == "realtime" {
        let (protocol, api, _) = apis.first()?;
        return Some(Route {
            protocol: protocol.clone(),
            package: String::new(),
            freeform: None,
            base_url: api.base_url.clone().filter(|url| !url.is_empty()),
            compatibility: None,
        });
    }
    // Transcription models use their named transcriptions protocol, not a provider package entrypoint.
    if model.kind == "transcription" {
        let (protocol, api, package) = apis
            .iter()
            .find(|(protocol, _, package)| protocol == "transcriptions" && package.is_some())?;
        return Some(Route {
            protocol: protocol.clone(),
            package: package.clone().unwrap_or_default(),
            freeform: None,
            base_url: api.base_url.clone().filter(|url| !url.is_empty()),
            compatibility: None,
        });
    }
    let suffix = format!("/{}s", model.kind);
    let eligible = |api: &(String, SourceApi, Option<String>)| {
        if model.kind == "chat" {
            truthy(&api.2) || truthy(&api.1.aisdk)
        } else {
            api.2
                .as_deref()
                .is_some_and(|entry| entry.ends_with(&suffix))
        }
    };
    // Preferred API routing is opt-in; Google Vertex is exempt upstream.
    let preferred = if recommended && provider_id != "google-vertex" {
        model
            .recommended_api
            .as_deref()
            .and_then(|name| apis.iter().position(|api| api.0 == name && eligible(api)))
    } else {
        None
    };
    let selected = preferred.or_else(|| apis.iter().position(eligible))?;
    let (protocol, api, opencodeai) = apis.into_iter().nth(selected)?;
    let package = match opencodeai {
        Some(package) => package,
        None => {
            let sdk = api.aisdk.clone().filter(|a| !a.is_empty())?;
            let shape = match protocol.as_str() {
                "responses" => Some("responses"),
                "chat-completions" => Some("completions"),
                _ => None,
            };
            let context = NativeContext {
                provider_id,
                model_id: Some(&model.id),
                shape,
                ..Default::default()
            };
            native(&sdk, &context).unwrap_or_else(|| aisdk(&sdk))
        }
    };
    if package.is_empty() {
        return None;
    }
    let compatibility = Compatibility {
        reasoning_field: api.reasoning_field.clone().filter(|f| !f.is_empty()),
        max_tokens_field: api
            .max_tokens_field
            .clone()
            .filter(|f| matches!(f.as_str(), "max_completion_tokens" | "max_tokens")),
        media_input: api
            .media_input
            .clone()
            .filter(|m| matches!(m.as_str(), "assets" | "state" | "root")),
        // Only a tested yes on this API turns one on; unset/false keeps protocol detection.
        supports_effort_updates: (api.effort_updates == Some(true)).then_some(true),
        supports_system_updates: (api.system_updates == Some(true)).then_some(true),
        ..Default::default()
    };
    let has_compatibility = compatibility.reasoning_field.is_some()
        || compatibility.max_tokens_field.is_some()
        || compatibility.media_input.is_some()
        || compatibility.supports_effort_updates.is_some()
        || compatibility.supports_system_updates.is_some();
    // An empty base_url is how models.dev says it has no URL for the API.
    let base_url = if BUILDS_OWN_URL.contains(&package.as_str()) {
        None
    } else {
        api.base_url.clone().filter(|u| !u.is_empty())
    };
    let freeform = api.freeform.as_ref().map(|names| {
        names
            .iter()
            .filter_map(|name| FreeformFormat::parse(name))
            .collect()
    });
    Some(Route {
        protocol,
        package,
        freeform,
        base_url,
        compatibility: has_compatibility.then_some(compatibility),
    })
}

/// `mostCommon(values)`: the most frequent value, the first seen on ties.
pub(super) fn most_common<T: Clone + Eq + std::hash::Hash>(values: &[T]) -> Option<T> {
    let mut counts: IndexMap<&T, usize> = IndexMap::new();
    for value in values {
        *counts.entry(value).or_insert(0) += 1;
    }
    let mut best: Option<(&T, usize)> = None;
    for (value, count) in counts {
        if best.is_none_or(|(_, n)| count > n) {
            best = Some((value, count));
        }
    }
    best.map(|(value, _)| value.clone())
}
