//! Catalog normalization into [`Snapshot`]s (eager and streaming), plus the included-model filters.

use super::cost::{cost, mode_cost, released};
use super::decode::{SourceMode, SourceModel, SourceProvider, d_mode, d_model, d_provider};
use super::route::{COMPATIBLE, Route, most_common, route};
use super::{OPENAI_SUBSCRIPTIONS, Snapshot, TYPES, VoiceEntry};
use crate::catalog::models_dev_v1::{is_v1, to_v2};
use crate::catalog::types::{
    Activation, Capabilities, Cost, HeaderMap, Limit, ModelExperimental, ModelInfo, ModelSpeed,
    ModelStatus, ModelTime, ProviderInfo, Variant, supports_text,
};
use crate::catalog::variant;
use crate::json::Object;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

/// v2 lists exact MIME types; opencode's capabilities use the broad kind.
fn modality(value: &str) -> String {
    if value == "application/pdf" {
        return "pdf".into();
    }
    let kind = value.split('/').next().unwrap_or("");
    if matches!(kind, "text" | "image" | "audio" | "video") {
        kind.into()
    } else {
        value.into()
    }
}

fn modalities(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for value in values.iter().map(|v| modality(v)) {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

struct ProviderDefaults<'a> {
    package: &'a str,
    base_url: Option<&'a str>,
}

#[derive(Default)]
struct ModelInput {
    name: Option<String>,
    cost: Option<Vec<Cost>>,
    headers: Option<HeaderMap>,
    body: Option<Object>,
    variants: Option<Vec<Variant>>,
    request_settings: Option<Object>,
    speed: Option<ModelSpeed>,
}

fn model_info(
    provider_id: &str,
    provider: &ProviderDefaults<'_>,
    id: String,
    model: &SourceModel,
    route: &Route,
    input: ModelInput,
) -> ModelInfo {
    // Per model, so it never merges into a model that overrides to a different package.
    let mut settings = Object::new();
    if let Some(url) = &route.base_url
        && Some(url.as_str()) != provider.base_url
    {
        settings.insert("baseURL".into(), json!(url));
    }
    if COMPATIBLE.contains(&route.package.as_str()) {
        settings.insert("provider".into(), json!(provider_id));
    }
    if let Some(extra) = input.request_settings {
        settings.extend(extra);
    }
    let limit = model.limit.as_ref();
    ModelInfo {
        id,
        model_id: model.id.clone(),
        provider_id: provider_id.to_string(),
        canonical: None,
        kind: Some(model.kind.clone()),
        family: model.family.clone().filter(|f| !f.is_empty()),
        name: input.name.unwrap_or_else(|| model.name.clone()),
        compatibility: route.compatibility.clone(),
        package: (!route.package.is_empty() && route.package != provider.package)
            .then(|| route.package.clone()),
        settings: if settings.is_empty() {
            None
        } else {
            Some(settings)
        },
        headers: input.headers,
        body: input.body,
        capabilities: Capabilities {
            tools: model.tools,
            freeform: route.freeform.clone(),
            updates: None,
            input: modalities(&model.input),
            output: modalities(&model.output),
            temperature: model.temperature,
        },
        variants: input.variants.unwrap_or_default(),
        experimental: input
            .speed
            .map(|speed| ModelExperimental { speed: Some(speed) }),
        time: ModelTime {
            released: released(&model.release_date),
        },
        cost: input.cost.unwrap_or_else(|| cost(model.cost.as_ref())),
        status: match model.status.as_deref() {
            Some("alpha") => ModelStatus::Alpha,
            Some("beta") => ModelStatus::Beta,
            Some("deprecated") => ModelStatus::Deprecated,
            _ => ModelStatus::Active,
        },
        enabled: true,
        limit: Limit {
            context: limit.and_then(|l| l.context).unwrap_or(0.0) as i64,
            input: limit.and_then(|l| l.input).map(|v| v as i64),
            output: limit.and_then(|l| l.output).unwrap_or(0.0) as i64,
        },
    }
}

/// `normalize(catalog)`: models.dev v2 (or v1, converted) providers → catalog snapshots.
pub fn normalize(input: &Object) -> Vec<Snapshot> {
    normalize_with_recommended(input, false)
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// Opt-in recommended API route selection.
pub fn normalize_with_recommended(input: &Object, recommended: bool) -> Vec<Snapshot> {
    normalize_with_options(input, recommended, false)
}

/// A provider's decoded models paired with their API routes, and its voice entries.
type ProviderSources = (Vec<(SourceModel, Route)>, Vec<VoiceEntry>);

/// Decode every model of a provider and pair it with its API route; also collect voice entries.
/// None when any model fails to decode, has an unsupported type, or no model is routed.
fn collect_sources(
    item: &SourceProvider<'_>,
    provider_id: &str,
    recommended: bool,
    unknown: &mut IndexSet<String>,
    failed: &mut Vec<(String, String)>,
) -> Option<ProviderSources> {
    let mut sources: Vec<(SourceModel, Route)> = vec![];
    let mut voices: Vec<VoiceEntry> = vec![];
    for (key, value) in item.models {
        let model = match d_model(value) {
            Ok(model) => model,
            Err(issue) => {
                failed.push((format!("{}/{key}", item.id), issue));
                return None;
            }
        };
        // Translation and streaming models are realtime too, but don't answer in speech or call tools.
        let voice_api = if model.kind == "realtime" {
            model.api.keys().next().cloned()
        } else {
            None
        };
        let speaks = model
            .output
            .iter()
            .any(|output| output.starts_with("audio"));
        if let Some(api) = voice_api
            && speaks
            && model.tools
            && model.status.as_deref() != Some("deprecated")
        {
            voices.push(VoiceEntry {
                id: model.id.clone(),
                name: model.name.clone(),
                api,
                release_date: model.release_date.clone(),
            });
        }
        // The fetch already asks for these types, but custom files and v1 catalogs may hold any type.
        if !TYPES.contains(&model.kind.as_str()) {
            return None;
        }
        if let Some(target) = route(provider_id, &model, unknown, recommended) {
            sources.push((model, target));
        }
    }
    if sources.is_empty() {
        return None;
    }
    Some((sources, voices))
}

/// Push the base model, its service-tier variants and its mode variants onto `models`.
fn expand_model(
    provider_id: &str,
    defaults: &ProviderDefaults<'_>,
    sources: &[(SourceModel, Route)],
    model: &SourceModel,
    route: &Route,
    speeds: bool,
    models: &mut Vec<ModelInfo>,
) -> Option<()> {
    let base_cost = cost(model.cost.as_ref());
    let mut base = model_info(
        provider_id,
        defaults,
        model.id.clone(),
        model,
        route,
        ModelInput {
            cost: Some(base_cost.clone()),
            ..Default::default()
        },
    );
    let mut probe = base.clone();
    if !route.package.is_empty() {
        probe.package = Some(route.package.clone());
    }
    let variants = variant::resolve(&probe, &variant::supports(&model.reasoning));
    base.variants = variants.clone();
    models.push(base);
    let modes: Vec<(&String, SourceMode)> = model
        .modes
        .iter()
        .flatten()
        .filter_map(|(k, v)| d_mode(v).map(|m| (k, m)))
        .collect();
    // The selected API needs to implement its own service tier; AI SDK bridges cannot.
    let mut tiers = if speeds && !route.package.starts_with("aisdk:") {
        model.service_tier.clone().unwrap_or_default()
    } else {
        vec![]
    };
    const TIERS: &[&str] = &["standby", "flex", "priority", "fast", "ultrafast"];
    tiers.sort_by_key(|tier| {
        TIERS
            .iter()
            .position(|name| name == tier)
            .unwrap_or(TIERS.len())
    });
    let identifiers: std::collections::HashSet<&str> = sources
        .iter()
        .map(|(source, _)| source.id.as_str())
        .collect();
    for tier in &tiers {
        let name = if tier == "priority" && !tiers.iter().any(|v| v == "fast") {
            "fast"
        } else {
            tier.as_str()
        };
        let id = format!("{}-{name}", model.id);
        if identifiers.contains(id.as_str()) {
            return None;
        }
        let existing_cost = modes
            .iter()
            .find(|(key, mode)| mode.service_tier.as_deref().unwrap_or(key.as_str()) == tier);
        let mode = SourceMode {
            cost: existing_cost.and_then(|(_, item)| item.cost.clone()),
            ..Default::default()
        };
        let mut request_settings = Object::new();
        let mut body = None;
        if route.protocol == "messages" && tier == "fast" {
            request_settings.insert("speed".into(), json!("fast"));
        } else if route.protocol == "converse" && tier != "priority" && tier != "flex" {
            body = Some(
                json!({"additionalModelRequestFields":{"service_tier": tier}})
                    .as_object()
                    .expect("json! object literal")
                    .clone(),
            );
        } else {
            request_settings.insert("serviceTier".into(), json!(tier));
        }
        models.push(model_info(
            provider_id,
            defaults,
            id,
            model,
            route,
            ModelInput {
                name: Some(format!("{} {}", model.name, capitalize(name))),
                cost: Some(mode_cost(model, &base_cost, tier, &mode)),
                body,
                request_settings: (!request_settings.is_empty()).then_some(request_settings),
                variants: Some(variants.clone()),
                speed: Some(ModelSpeed {
                    base: model.id.clone(),
                    id: name.to_owned(),
                    faster: tier != "standby" && tier != "flex",
                }),
                ..Default::default()
            },
        ));
    }
    for (mode, options) in modes {
        if tiers
            .iter()
            .any(|tier| tier == options.service_tier.as_ref().unwrap_or(mode))
        {
            return None;
        }
        let speed = (speeds && TIERS.contains(&mode.as_str())).then(|| ModelSpeed {
            base: model.id.clone(),
            id: mode.to_string(),
            faster: mode != "standby" && mode != "flex",
        });
        models.push(model_info(
            provider_id,
            defaults,
            format!("{}-{mode}", model.id),
            model,
            route,
            ModelInput {
                name: Some(format!("{} {}", model.name, capitalize(mode))),
                cost: Some(mode_cost(model, &base_cost, mode, &options)),
                headers: options.headers.clone(),
                body: options.body.clone(),
                variants: Some(variants.clone()),
                speed,
                ..Default::default()
            },
        ));
    }
    Some(())
}

/// One provider's normalization: models.dev entry -> snapshot, or None when the
/// provider is skipped (subscription-only, undecodable, or no routed models).
fn process_provider(
    value: &Value,
    recommended: bool,
    speeds: bool,
    subscriptions: &IndexMap<String, Vec<String>>,
    unknown: &mut IndexSet<String>,
    failed: &mut Vec<(String, String)>,
) -> Option<Snapshot> {
    let item = d_provider(value)?;
    if OPENAI_SUBSCRIPTIONS.contains(&item.id.as_str()) {
        return None;
    }
    let provider_id = item.id.clone();
    let (sources, voices) = collect_sources(&item, &provider_id, recommended, unknown, failed)?;
    // v2 lists APIs per model, so the provider defaults are what most of its models use. A model that
    // builds its own URL would inherit a provider baseURL, so then every model carries its own instead.
    let packages: Vec<String> = sources
        .iter()
        .filter(|(_, route)| !route.package.is_empty())
        .map(|(_, route)| route.package.clone())
        .collect();
    let package = most_common(&packages)?;
    let urls: Vec<Option<String>> = sources
        .iter()
        .filter(|(_, route)| !route.package.is_empty())
        .map(|(_, route)| route.base_url.clone())
        .collect();
    let base_url = if urls.iter().all(Option::is_some) {
        most_common(&urls).flatten()
    } else {
        None
    };
    let info = ProviderInfo {
        id: provider_id.clone(),
        canonical: None,
        integration_id: None,
        name: item.name.clone(),
        activation: Activation::Auto,
        package: package.clone(),
        compatibility: None,
        settings: base_url.as_ref().map(|url| {
            let mut o = Object::new();
            o.insert("baseURL".into(), json!(url));
            o
        }),
        headers: None,
        body: None,
    };
    let defaults = ProviderDefaults {
        package: &package,
        base_url: base_url.as_deref(),
    };
    let mut models = vec![];
    for (model, route) in &sources {
        expand_model(
            &provider_id,
            &defaults,
            &sources,
            model,
            route,
            speeds,
            &mut models,
        )?;
    }
    let subscriptions =
        (provider_id == "openai" && !subscriptions.is_empty()).then(|| subscriptions.clone());
    Some(Snapshot {
        info,
        models,
        voices,
        environment: item.env.clone(),
        subscriptions,
    })
}

/// The upstream opt-in model catalog switches. Neither flag affects default normalization.
pub fn normalize_with_options(input: &Object, recommended: bool, speeds: bool) -> Vec<Snapshot> {
    let converted;
    let catalog = if is_v1(input) {
        converted = to_v2(input);
        &converted
    } else {
        input
    };
    let mut failed: Vec<(String, String)> = vec![];
    let mut unknown: IndexSet<String> = IndexSet::new();
    let mut snapshots = vec![];
    let subscriptions: IndexMap<String, Vec<String>> = OPENAI_SUBSCRIPTIONS
        .iter()
        .filter_map(|id| {
            catalog
                .get(*id)
                .and_then(subscription_ids)
                .map(|ids| (id.to_string(), ids))
        })
        .collect();
    for value in catalog.values() {
        if let Some(snapshot) = process_provider(
            value,
            recommended,
            speeds,
            &subscriptions,
            &mut unknown,
            &mut failed,
        ) {
            snapshots.push(snapshot);
        }
    }
    log_normalize_skips(&failed, &unknown);
    snapshots
}

/// Log the models/APIs a normalization skipped (parse failures and unknown entrypoints).
fn log_normalize_skips(failed: &[(String, String)], unknown: &IndexSet<String>) {
    if !failed.is_empty() {
        let models: Vec<&str> = failed.iter().take(10).map(|(m, _)| m.as_str()).collect();
        tracing::warn!(count = failed.len(), models = ?models, issue = %failed[0].1, "Skipped models.dev models that failed to parse");
    }
    if !unknown.is_empty() {
        tracing::debug!(entrypoints = ?unknown, "Skipped models.dev APIs with entrypoints this build doesn't have");
    }
}

/// Streaming counterpart of [`normalize_with_options`]: parses the catalog object
/// entry by entry, so only one provider's DOM exists at a time instead of the whole
/// catalog's (measured: the full DOM peaks at ~180 MB RSS for the current snapshot,
/// ~4x the settled catalog). Providers are processed exactly as the DOM loop does via
/// [`process_provider`]; v1 catalogs (any provider with an `npm` field) abort with a
/// `v1-catalog` error so callers fall back to the DOM path.
pub fn normalize_streaming(
    text: &str,
    recommended: bool,
    speeds: bool,
) -> Result<Vec<Snapshot>, String> {
    struct Outcome {
        snapshots: Vec<Snapshot>,
        failed: Vec<(String, String)>,
        unknown: IndexSet<String>,
        subscriptions: IndexMap<String, Vec<String>>,
    }
    struct Providers {
        recommended: bool,
        speeds: bool,
        subscriptions: IndexMap<String, Vec<String>>,
    }
    impl<'de> serde::de::Visitor<'de> for Providers {
        type Value = Result<Outcome, String>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a models.dev catalog object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let Providers {
                recommended,
                speeds,
                subscriptions,
            } = self;
            let mut snapshots = vec![];
            let mut failed = vec![];
            let mut unknown = IndexSet::new();
            let mut subscriptions = subscriptions;
            while let Some((key, value)) = map.next_entry::<String, Value>()? {
                if value.get("npm").is_some_and(|v| v.is_string()) {
                    return Err(serde::de::Error::custom("v1-catalog"));
                }
                if OPENAI_SUBSCRIPTIONS.contains(&key.as_str()) {
                    if let Some(ids) = subscription_ids(&value) {
                        subscriptions.insert(key, ids);
                    }
                    continue;
                }
                if let Some(snapshot) = process_provider(
                    &value,
                    recommended,
                    speeds,
                    &subscriptions,
                    &mut unknown,
                    &mut failed,
                ) {
                    snapshots.push(snapshot);
                }
            }
            Ok(Ok(Outcome {
                snapshots,
                failed,
                unknown,
                subscriptions,
            }))
        }
    }
    use serde::de::Deserializer as _;
    let mut de = serde_json::Deserializer::from_str(text);
    let outcome = match de.deserialize_map(Providers {
        recommended,
        speeds,
        subscriptions: IndexMap::new(),
    }) {
        Ok(outcome) => outcome?,
        Err(e) => return Err(e.to_string()),
    };
    de.end().map_err(|e| e.to_string())?;
    log_normalize_skips(&outcome.failed, &outcome.unknown);
    let mut snapshots = outcome.snapshots;
    if let Some(snap) = snapshots.iter_mut().find(|s| s.info.id == "openai")
        && !outcome.subscriptions.is_empty()
    {
        snap.subscriptions = Some(outcome.subscriptions.clone());
    }
    Ok(snapshots)
}

/// One hidden subscription provider's model IDs (`Subscription`): each listed model's `id`, then `<id>-<mode>` for its
/// modes. `None` when the list doesn't decode.
fn subscription_ids(value: &Value) -> Option<Vec<String>> {
    let models = value.as_object()?.get("models")?.as_object()?;
    let mut ids = vec![];
    for model in models.values() {
        let model = model.as_object()?;
        let id = model.get("id")?.as_str()?;
        let modes = match model.get("experimental") {
            None => None,
            Some(Value::Object(experimental)) => match experimental.get("modes") {
                None => None,
                Some(Value::Object(modes)) => Some(modes),
                Some(_) => return None,
            },
            Some(_) => return None,
        };
        ids.push(id.to_string());
        ids.extend(
            modes
                .into_iter()
                .flat_map(|m| m.keys())
                .map(|mode| format!("{id}-{mode}")),
        );
    }
    Some(ids)
}

/// Decode `api.json` text as a JSON record.
pub fn decode_catalog(text: &str) -> Result<Object, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err("Expected an object".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// `decodeSnapshot(text)`: decode and normalize a catalog text.
pub fn decode_snapshot(text: &str) -> Result<Vec<Snapshot>, String> {
    // OpenCode 2.4.6 applies each model's `recommended_api` unconditionally (it removed the
    // `recommended_api` flag), so the canonical catalog is the recommended one.
    normalize_streaming(text, true, false)
        .or_else(|_| decode_catalog(text).map(|catalog| normalize_with_recommended(&catalog, true)))
}

/// Bedrock entries that require inference profiles on Bedrock Runtime.
pub const BEDROCK_PROFILE_ONLY_IDS: &[&str] = &[
    "amazon.nova-2-lite-v1:0",
    "anthropic.claude-fable-5",
    "anthropic.claude-fable-5-1",
    "anthropic.claude-haiku-4-5-20251001-v1:0",
    "anthropic.claude-haiku-5-5",
    "anthropic.claude-opus-4-1-20250805-v1:0",
    "anthropic.claude-opus-4-5-20251101-v1:0",
    "anthropic.claude-opus-4-7",
    "anthropic.claude-opus-4-8",
    "anthropic.claude-opus-5",
    "anthropic.claude-sonnet-4-5-20250929-v1:0",
    "anthropic.claude-sonnet-5",
    "anthropic.claude-sonnet-5-5",
    "deepseek.r1-v1:0",
    "meta.llama4-maverick-17b-instruct-v1:0",
    "meta.llama4-scout-17b-instruct-v1:0",
    "mistral.pixtral-large-2502-v1:0",
    "writer.palmyra-x4-v1:0",
    "writer.palmyra-x5-v1:0",
];

/// Providers replaced by canonical Azure / Google Vertex.
pub const DROPPED_PROVIDERS: &[&str] = &["azure-cognitive-services", "google-vertex-anthropic"];

/// Per-model inclusion rule of [`filter_snapshots`] (shared so the models.dev plugin can
/// filter on the fly over borrowed snapshots instead of cloning a filtered copy).
pub fn model_included(provider_id: &str, m: &ModelInfo) -> bool {
    m.status != ModelStatus::Deprecated
        && (m.kind.as_deref().unwrap_or("chat") != "chat" || supports_text(&m.capabilities))
        && !(provider_id == "amazon-bedrock"
            && BEDROCK_PROFILE_ONLY_IDS.contains(&m.model_id.as_str()))
}

/// `snapshots(data)` of the models.dev plugin: drop legacy aliases, deprecated and Bedrock profile-only
/// models, and chat models without text. Non-chat models are kept for lookups; the model service never
/// offers them for sessions.
pub fn filter_snapshots(data: &[Snapshot]) -> Vec<Snapshot> {
    data.iter()
        .filter(|p| !DROPPED_PROVIDERS.contains(&p.info.id.as_str()))
        .map(|p| Snapshot {
            info: p.info.clone(),
            voices: p.voices.clone(),
            environment: p.environment.clone(),
            subscriptions: p.subscriptions.clone(),
            models: p
                .models
                .iter()
                .filter(|m| model_included(&p.info.id, m))
                .cloned()
                .collect(),
        })
        .collect()
}
