//! LiteLLM catalog transform (`plugin/provider/litellm.ts` provider
//! transform, 2.5.1): discovered deployments grouped into models on the
//! `litellm` provider over the openai-compatible package.

use serde_json::Value;

use super::types::{Activation, Capabilities, Cost};
use super::variant;
use super::{CatalogPlugin, ProviderEditor};
use crate::types::Compatibility;

pub const PROVIDER_ID: &str = "litellm";
pub const INTEGRATION_ID: &str = "litellm";
pub const PACKAGE: &str = "@opencode/ai/providers/openai-compatible";

fn known_model(editor: &ProviderEditor, target: &str) -> Option<super::types::ModelInfo> {
    let (prefix, bare) = match target.split_once('/') {
        Some((prefix, bare)) if !prefix.starts_with('@') => (Some(prefix), bare),
        _ => (None, target),
    };
    let own = prefix.map(|prefix| match prefix {
        "bedrock" => "amazon-bedrock",
        "fireworks" => "fireworks-ai",
        "gemini" => "google",
        "opencode-zen" => "opencode",
        "vertex" => "google-vertex",
        other => other,
    });
    let mut catalogs = Vec::new();
    if let Some(own) = own.filter(|own| *own != PROVIDER_ID) {
        catalogs.push(own);
    }
    for maker in [
        "openai",
        "anthropic",
        "google",
        "xai",
        "mistral",
        "deepseek",
    ] {
        if Some(maker) != own && maker != PROVIDER_ID {
            catalogs.push(maker);
        }
    }
    [target, bare].into_iter().find_map(|candidate| {
        catalogs.iter().find_map(|catalog| {
            editor
                .get(catalog)
                .and_then(|record| record.models.get(candidate))
                .filter(|model| model.enabled)
                .cloned()
        })
    })
}

/// One discovered LiteLLM model after deployment grouping.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    /// LiteLLM deployment target (`litellm_params.model`), when reported.
    pub upstream: Option<String>,
    /// Other deployment target names that may resolve to a models.dev entry.
    pub targets: Vec<String>,
    /// `true` when the gateway only returned `/v1/models` data.
    pub plain: bool,
    pub chat: Option<bool>,
    pub claude: bool,
    pub context: Option<i64>,
    pub output: Option<i64>,
    pub modalities: Option<Vec<String>>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    pub efforts: Option<Vec<String>>,
    pub default_effort: Option<String>,
    pub cost: Option<Cost>,
}

/// Discovered LiteLLM state applied to the catalog (`{baseURL, models}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub base_url: String,
    pub models: Vec<DiscoveredModel>,
}

/// `ctx.provider.transform` of the LiteLLM plugin.
pub fn apply(editor: &mut ProviderEditor, state: &State) {
    if state.models.is_empty() {
        return;
    }
    editor.update(PROVIDER_ID, |provider| {
        provider.name = "LiteLLM".to_string();
        provider.integration_id = Some(INTEGRATION_ID.to_string());
        provider.package = PACKAGE.to_string();
        // Discovery succeeded, so the provider works without a stored key
        // too, as a proxy without a master key does.
        provider.activation = Activation::Enabled;
        let mut settings = provider.settings.clone().unwrap_or_default();
        settings.insert("baseURL".into(), Value::String(state.base_url.clone()));
        settings.insert("provider".into(), Value::String(PROVIDER_ID.to_string()));
        provider.settings = Some(settings);
    });
    for item in &state.models {
        // `catalogModel` first resolves the gateway target to its upstream models.dev definition.
        let known = item
            .upstream
            .iter()
            .chain(item.targets.iter())
            .chain(std::iter::once(&item.id))
            .find_map(|target| known_model(editor, target));
        let configured = editor
            .get(PROVIDER_ID)
            .is_some_and(|record| record.models.contains_key(&item.id));
        if known
            .as_ref()
            .is_some_and(|model| model.kind.as_deref().is_some_and(|kind| kind != "chat"))
            && !configured
        {
            continue;
        }
        editor.update_model(PROVIDER_ID, &item.id, |model| {
            model.model_id = item.id.clone();
            model.name = known
                .as_ref()
                .map(|known| known.name.clone())
                .unwrap_or_else(|| item.id.clone());
            if let Some(known) = &known {
                if known.family.is_some() {
                    model.family = known.family.clone();
                }
                model.limit = known.limit;
                model.time = known.time;
                model.status = known.status;
            }
            // Tools and media stay off unless LiteLLM reports them, so a
            // text-only model never receives an image.
            if !item.plain || !configured {
                let input = item.modalities.clone().unwrap_or_else(|| {
                    known.as_ref().map_or_else(
                        || vec!["text".to_string()],
                        |known| {
                            known
                                .capabilities
                                .input
                                .iter()
                                .filter(|value| {
                                    known.package.as_deref() != Some(PACKAGE)
                                        || **value == "text"
                                        || **value == "image"
                                        || **value == "pdf"
                                })
                                .cloned()
                                .collect()
                        },
                    )
                });
                model.capabilities = Capabilities {
                    tools: item
                        .tools
                        .or_else(|| known.as_ref().map(|known| known.capabilities.tools))
                        .unwrap_or(false),
                    freeform: None,
                    updates: None,
                    input,
                    output: vec!["text".to_string()],
                    temperature: known
                        .as_ref()
                        .and_then(|known| known.capabilities.temperature),
                    top_p: None,
                    top_k: None,
                };
            }
            if let Some(context) = item.context {
                model.limit.context = context;
            }
            if let Some(output) = item.output {
                model.limit.output = output;
            }
            if let Some(cost) = &item.cost {
                model.cost = vec![cost.clone()];
            }
            // LiteLLM forwards Claude's `cache_control` breakpoints to
            // Anthropic, Bedrock and Vertex. An existing cache format wins
            // (upstream spread order).
            if item.claude {
                model.compatibility = Some(match &model.compatibility {
                    Some(existing) if existing.cache_format.is_some() => existing.clone(),
                    Some(existing) => Compatibility {
                        cache_format: Some("anthropic".to_string()),
                        ..existing.clone()
                    },
                    None => Compatibility {
                        cache_format: Some("anthropic".to_string()),
                        ..Default::default()
                    },
                });
            }
            let effort = item.efforts.clone().or_else(|| {
                known
                    .as_ref()
                    .filter(|known| !known.variants.is_empty())
                    .map(|known| {
                        known
                            .variants
                            .iter()
                            .map(|variant| variant.id.clone())
                            .collect()
                    })
            });
            let reasoning = item.reasoning.unwrap_or(effort.is_some());
            if reasoning {
                let mut probe = model.clone();
                probe.package = Some(PACKAGE.to_string());
                let supports = effort.map_or_else(
                    || vec![variant::Support::effort()],
                    |values| {
                        vec![variant::Support::Effort {
                            values: Some(values),
                        }]
                    },
                );
                model.variants = variant::resolve(&probe, &supports);
                if let Some(default) = &item.default_effort
                    && model.variants.iter().any(|variant| variant.id == *default)
                {
                    let mut settings = model.settings.clone().unwrap_or_default();
                    settings.insert("reasoningEffort".into(), Value::String(default.clone()));
                    model.settings = Some(settings);
                }
            } else {
                model.variants.clear();
            }
        });
    }
}

/// The LiteLLM catalog plugin over discovered state.
pub struct LiteLLM {
    pub state: State,
}

impl CatalogPlugin for LiteLLM {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        apply(editor, &self.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ProviderEditor;
    use crate::catalog::types::{Cost, CostCache};
    use serde_json::json;

    fn discovered() -> State {
        State {
            base_url: "http://localhost:4000/v1".to_string(),
            models: vec![DiscoveredModel {
                id: "claude-sonnet-4-5".to_string(),
                upstream: Some("anthropic/claude-sonnet-4-5".into()),
                targets: vec!["claude-sonnet-4-5".into()],
                plain: false,
                chat: Some(true),
                claude: true,
                context: Some(200_000),
                output: Some(64_000),
                modalities: Some(vec!["text".into(), "image".into(), "pdf".into()]),
                tools: Some(true),
                reasoning: Some(true),
                efforts: None,
                default_effort: None,
                cost: Some(Cost {
                    tier: None,
                    input: 3.0,
                    output: 15.0,
                    cache: CostCache {
                        read: 0.3,
                        write: 3.75,
                    },
                }),
            }],
        }
    }

    #[test]
    fn transform_sets_provider_and_model_fields() {
        let mut editor = ProviderEditor::default();
        apply(&mut editor, &discovered());
        let record = editor.get("litellm").expect("litellm provider");
        assert_eq!(record.provider.name, "LiteLLM");
        assert_eq!(record.provider.integration_id.as_deref(), Some("litellm"));
        assert_eq!(record.provider.package, PACKAGE);
        let settings = record.provider.settings.clone().unwrap();
        assert_eq!(settings["baseURL"], json!("http://localhost:4000/v1"));
        assert_eq!(settings["provider"], json!("litellm"));
        let model = record
            .models
            .get("claude-sonnet-4-5")
            .expect("discovered model");
        assert!(model.capabilities.tools);
        assert_eq!(model.capabilities.input, ["text", "image", "pdf"]);
        assert_eq!(model.limit.context, 200_000);
        assert_eq!(model.limit.output, 64_000);
        assert_eq!(model.cost.len(), 1);
        assert_eq!(model.cost[0].input, 3.0);
        assert_eq!(
            model
                .compatibility
                .as_ref()
                .unwrap()
                .cache_format
                .as_deref(),
            Some("anthropic")
        );
        let variant_names: Vec<&str> = model.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(variant_names, ["low", "medium", "high"]);
    }

    #[test]
    fn transform_uses_upstream_model_metadata_for_proxy_aliases() {
        let mut editor = ProviderEditor::default();
        editor.update_model("anthropic", "claude-opus-4-6", |model| {
            model.name = "Claude Opus 4.6".into();
            model.family = Some("claude-opus".into());
            model.limit.context = 500_000;
            model.limit.output = 64_000;
            model.time.released = 1_700_000_000_000.0;
            model.status = super::super::types::ModelStatus::Beta;
            model.capabilities.tools = true;
            model.capabilities.input = vec!["text".into(), "image".into()];
        });
        let state = State {
            base_url: "http://localhost:4000/v1".into(),
            models: vec![DiscoveredModel {
                id: "proxy-opus".into(),
                upstream: Some("anthropic/claude-opus-4-6".into()),
                context: Some(400_000),
                ..Default::default()
            }],
        };
        apply(&mut editor, &state);
        let model = &editor.get(PROVIDER_ID).unwrap().models["proxy-opus"];
        assert_eq!(model.name, "Claude Opus 4.6");
        assert_eq!(model.family.as_deref(), Some("claude-opus"));
        assert_eq!(model.limit.context, 400_000);
        assert_eq!(model.limit.output, 64_000);
        assert_eq!(model.time.released, 1_700_000_000_000.0);
        assert_eq!(model.status, super::super::types::ModelStatus::Beta);
        assert!(model.capabilities.tools);
        assert_eq!(model.capabilities.input, ["text", "image"]);
    }

    #[test]
    fn plain_fallback_preserves_configured_model_capabilities() {
        let mut editor = ProviderEditor::default();
        editor.update_model(PROVIDER_ID, "configured-proxy", |model| {
            model.name = "Configured proxy".into();
            model.capabilities.tools = true;
            model.capabilities.input = vec!["text".into(), "image".into()];
        });
        let state = State {
            models: vec![DiscoveredModel {
                id: "configured-proxy".into(),
                plain: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        apply(&mut editor, &state);
        let model = &editor.get(PROVIDER_ID).unwrap().models["configured-proxy"];
        assert_eq!(model.name, "configured-proxy");
        assert!(model.capabilities.tools);
        assert_eq!(model.capabilities.input, ["text", "image"]);
    }
}
