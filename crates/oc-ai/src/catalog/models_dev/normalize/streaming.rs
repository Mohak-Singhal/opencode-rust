//! Streaming catalog normalization, snapshot decoding and included-model
//! filters (extracted from `normalize.rs`; re-exported at `normalize::`).

use indexmap::{IndexMap, IndexSet};
use serde_json::Value;

use super::super::OPENAI_SUBSCRIPTIONS;
use super::super::Snapshot;
use super::{normalize_with_recommended, process_provider};
use crate::catalog::types::{ModelInfo, ModelStatus, supports_text};
use crate::json::Object;

/// Log the models/APIs a normalization skipped (parse failures and unknown entrypoints).
pub(super) fn log_normalize_skips(failed: &[(String, String)], unknown: &IndexSet<String>) {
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
pub(super) fn subscription_ids(value: &Value) -> Option<Vec<String>> {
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
