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

/// One discovered LiteLLM model after deployment grouping.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    pub claude: bool,
    pub context: Option<i64>,
    pub output: Option<i64>,
    pub tools: bool,
    pub vision: bool,
    pub pdf: bool,
    pub reasoning: bool,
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
        editor.update_model(PROVIDER_ID, &item.id, |model| {
            model.model_id = item.id.clone();
            model.name = item.id.clone();
            // Tools and media stay off unless LiteLLM reports them, so a
            // text-only model never receives an image.
            let mut input = vec!["text".to_string()];
            if item.vision {
                input.push("image".to_string());
            }
            if item.pdf {
                input.push("pdf".to_string());
            }
            model.capabilities = Capabilities {
                tools: item.tools,
                freeform: None,
                updates: None,
                input,
                output: vec!["text".to_string()],
                temperature: None,
                top_p: None,
                top_k: None,
            };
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
            if item.reasoning {
                let mut probe = model.clone();
                probe.package = Some(PACKAGE.to_string());
                model.variants = variant::resolve_default(&probe).into_iter().collect();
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
                claude: true,
                context: Some(200_000),
                output: Some(64_000),
                tools: true,
                vision: true,
                pdf: true,
                reasoning: true,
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
}
