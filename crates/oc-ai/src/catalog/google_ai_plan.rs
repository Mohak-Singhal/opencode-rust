//! Google AI plan catalog transform (`plugin/provider/google-ai-plan.ts`
//! provider + model transforms, 2.5.1): the plan's models cloned from the
//! `google` provider onto `google-ai-plan` over the Interactions package,
//! with effort variants respelled and no cost (usage counts against the plan).
//! The hydrogen model becomes the default when no default is configured.

use serde_json::json;

use super::types::ProviderInfo;
use super::variant;
use super::{CatalogPlugin, ModelEditor, ProviderEditor};

pub const PROVIDER_ID: &str = "google-ai-plan";
pub const INTEGRATION_ID: &str = "google-ai-plan";
pub const PACKAGE: &str = "@opencode/ai/providers/google/interactions";
pub const NAME: &str = "Google AI Ultra plan";
const BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// The release models with Google's official names, in preference order
/// (Hydrogen first, Google's recommended default).
const MODELS: [(&str, &str); 4] = [
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
    ("gemini-flash-lite-latest", "Gemini Flash-Lite Latest"),
];

/// The catalog plugin (`GoogleAIPlanPlugin` transforms).
pub struct GoogleAIPlan;

impl CatalogPlugin for GoogleAIPlan {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let Some(google) = editor.get("google").cloned() else {
            return;
        };
        let mut info = ProviderInfo::empty(PROVIDER_ID);
        info.name = NAME.into();
        info.integration_id = Some(INTEGRATION_ID.into());
        info.package = PACKAGE.into();
        // Google requires clients to allow requests on this endpoint up to 60 minutes.
        info.settings = Some(
            json!({
                "baseURL": BASE_URL,
                "headerTimeout": 3_600_000,
                "chunkTimeout": 3_600_000,
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );
        let mut models = Vec::new();
        for (id, display) in MODELS {
            let Some(model) = google.models.get(id) else {
                continue;
            };
            let mut model = model.clone();
            model.provider_id = PROVIDER_ID.into();
            model.name = display.to_string();
            model.package = Some(PACKAGE.into());
            // The catalog may have spelled the efforts for generateContent;
            // respell them for Interactions.
            let effort_values: Vec<String> = model
                .variants
                .iter()
                .map(|variant| variant.id.clone())
                .collect();
            let refs: Vec<&str> = effort_values.iter().map(String::as_str).collect();
            let mut probe = model.clone();
            probe.package = Some(PACKAGE.into());
            model.variants = variant::resolve(&probe, &[variant::Support::efforts(&refs)])
                .into_iter()
                .collect();
            // Show thinking with Google's default thinking level too.
            let mut settings = model.settings.clone().unwrap_or_default();
            settings.insert("thinkingSummaries".into(), json!("auto"));
            model.settings = Some(settings);
            // Usage counts against the plan.
            model.cost = vec![];
            models.push(model);
        }
        editor.add(info, models, None);
    }

    fn models(&mut self, editor: &mut ModelEditor) {
        // Google's recommended default for new sessions, unless configured.
        if editor.default_model().is_none()
            && editor.get(PROVIDER_ID, "gemini-4-hydrogen").is_some()
        {
            editor.set_default(PROVIDER_ID, "gemini-4-hydrogen");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::types::{Capabilities, Limit, ModelInfo, ModelStatus, ModelTime};
    use indexmap::IndexMap;

    fn google_model(id: &str, name: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            model_id: id.into(),
            provider_id: "google".into(),
            canonical: None,
            kind: None,
            family: None,
            name: name.into(),
            compatibility: None,
            package: Some("@opencode/ai/providers/google".into()),
            settings: None,
            headers: None,
            body: None,
            capabilities: Capabilities::default(),
            variants: vec![],
            experimental: None,
            time: ModelTime::default(),
            cost: vec![crate::catalog::types::Cost {
                tier: None,
                input: 1.0,
                output: 2.0,
                cache: Default::default(),
            }],
            status: ModelStatus::Active,
            enabled: true,
            limit: Limit::default(),
        }
    }

    #[test]
    fn transform_clones_google_models_with_plan_fields() {
        let mut editor = ProviderEditor::default();
        let mut google = ProviderInfo::empty("google");
        google.name = "Google".into();
        let flash = google_model("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite (old name)");
        let hydrogen = google_model("gemini-4-hydrogen", "Gemini 4 Hydrogen (old name)");
        editor.add(google, vec![flash, hydrogen], None);
        GoogleAIPlan.providers(&mut editor);
        let record = editor.get(PROVIDER_ID).expect("plan provider added");
        assert_eq!(record.provider.name, NAME);
        assert_eq!(record.provider.package, PACKAGE);
        assert_eq!(
            record
                .provider
                .settings
                .as_ref()
                .and_then(|s| s.get("baseURL"))
                .and_then(|v| v.as_str()),
            Some(BASE_URL)
        );
        // Hydrogen first (preference order), then Flash-Lite.
        let ids: Vec<&str> = record.models.keys().map(String::as_str).collect();
        assert_eq!(ids, vec!["gemini-4-hydrogen", "gemini-3.5-flash-lite"]);
        let hydrogen = &record.models["gemini-4-hydrogen"];
        assert_eq!(hydrogen.name, "Gemini 4 Hydrogen");
        assert_eq!(hydrogen.provider_id, PROVIDER_ID);
        assert!(hydrogen.cost.is_empty());
        assert_eq!(
            hydrogen
                .settings
                .as_ref()
                .and_then(|s| s.get("thinkingSummaries"))
                .and_then(|v| v.as_str()),
            Some("auto")
        );
        let _ = IndexMap::<String, ModelInfo>::new();
    }
}
