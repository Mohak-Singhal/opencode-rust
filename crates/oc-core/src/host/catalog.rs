//! Model, provider, agent and generation catalog operations the host exposes to tools.

use super::CoreHost;
use oc_tools::host::*;
use serde_json::Value;

/// A catalog model as the `opencode_models` tool lists it.
fn model_summary(model: &oc_ai::catalog::ModelInfo) -> ModelSummary {
    ModelSummary {
        provider_id: model.provider_id.clone(),
        id: model.id.clone(),
        name: model.name.clone(),
        family: model.family.clone(),
        released: model.time.released,
        variants: model.variants.iter().map(|v| v.id.clone()).collect(),
        cost: serde_json::to_value(&model.cost).unwrap_or(Value::Array(vec![])),
        status: serde_json::to_value(model.status)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "active".into()),
        input: model.capabilities.input.clone(),
    }
}

impl CoreHost {
    pub(super) async fn models_available(&self) -> Result<Vec<ModelSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("models are unavailable")?;
        Ok(catalog
            .available_models()
            .into_iter()
            .map(model_summary)
            .collect())
    }

    pub(super) async fn models_list(&self, types: &[String]) -> Result<Vec<ModelSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("models are unavailable")?;
        Ok(catalog
            .available_models_of(types)
            .into_iter()
            .map(model_summary)
            .collect())
    }

    pub(super) async fn generate_image(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("image generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("image generation is unavailable")?;
        engine
            .generate_image(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn generate_decisions(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("decision generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("decision generation is unavailable")?;
        engine
            .generate_decisions(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn generate_video_start(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("video generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("video generation is unavailable")?;
        engine
            .generate_video_start(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn generate_video_wait(&self, id: &str) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("video generation is unavailable")?;
        engine
            .generate_video_wait(id)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn generate_video_cancel(&self, id: &str) -> Result<(), String> {
        let Some(engine) = self.engine.as_ref().and_then(std::sync::Weak::upgrade) else {
            return Ok(());
        };
        let _ = engine.generate_video_cancel(id).await;
        Ok(())
    }

    pub(super) async fn providers_list(&self) -> Result<Vec<ProviderSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("providers are unavailable")?;
        Ok(catalog
            .available_providers()
            .into_iter()
            .map(|p| ProviderSummary {
                id: p.id.clone(),
                name: p.name.clone(),
            })
            .collect())
    }

    pub(super) async fn agent_resolve(&self, name: &str) -> Result<Option<AgentSummary>, String> {
        let agents = self.app.agents.read();
        Ok(agents.items.get(name).map(|a| AgentSummary {
            id: a.id.clone(),
            name: a.name.clone(),
            mode: serde_json::to_value(a.mode)
                .expect("an enum serializes to JSON")
                .as_str()
                .unwrap_or("primary")
                .to_string(),
            hidden: a.hidden,
            description: a.description.clone(),
            model: a.model.clone(),
        }))
    }
}
