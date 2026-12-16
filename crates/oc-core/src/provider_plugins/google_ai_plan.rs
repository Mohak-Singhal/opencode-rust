//! Per-location integration registries for the Google AI plan plugin's
//! `retry` hook (`google-ai-plan.ts` 401 refresh-and-replay): the hook
//! resolves the location's active `google-ai-plan` credential through its
//! own `Integrations` registry, like Azure's registry for its hooks.

use std::collections::HashMap;
use std::sync::Arc;

use oc_ai::credentials::Integrations;
use parking_lot::Mutex;

/// The built-in plugin's id (its hooks run only where it is enabled).
pub const PLUGIN_ID: &str = "opencode.provider.google-ai-plan";
/// The provider (and integration) the hooks apply to.
pub const PROVIDER_ID: &str = oc_ai::catalog::google_ai_plan::PROVIDER_ID;
/// The OAuth method whose credential the 401 hook refreshes.
pub const METHOD_ID: &str = oc_ai::credentials::flows::google_ai_plan::METHOD_ID;

#[derive(Default)]
pub struct GoogleAIPlanProviders {
    integrations: Mutex<HashMap<String, Arc<Integrations>>>,
}

impl GoogleAIPlanProviders {
    /// Location `key`'s integration registry.
    pub fn register(&self, key: &str, integrations: Arc<Integrations>) {
        self.integrations
            .lock()
            .insert(key.to_string(), integrations);
    }

    pub fn remove(&self, key: &str) {
        self.integrations.lock().remove(key);
    }

    pub fn get(&self, key: &str) -> Option<Arc<Integrations>> {
        self.integrations.lock().get(key).cloned()
    }
}
