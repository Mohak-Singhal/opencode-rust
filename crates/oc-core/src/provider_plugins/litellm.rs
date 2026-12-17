use crate::bus::Bus;
use crate::shared_cache::{FOREVER, INTERVAL, SharedCache};
use indexmap::IndexMap;
use oc_ai::catalog::litellm::State;
use oc_ai::credentials::{CredentialValue, Integrations};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;
mod discovery;
pub use discovery::fetch_models;
/// The built-in plugin id (gated by the location's `plugins` configuration).
pub const PLUGIN_ID: &str = "opencode.provider.litellm";
/// The value a load applies: its cache key plus the discovered state.
#[derive(Debug, Clone, PartialEq)]
struct LoadedState {
    cache_key: String,
    state: State,
}
/// What one load found: the connection it was made for and the disposition
/// of its value (keep current / clear / set).
struct Loaded {
    connection: Option<String>,
    value: Option<Option<LoadedState>>,
}
struct Location {
    key: String,
    entries: RwLock<Vec<oc_config::schema::Entry>>,
    integrations: RwLock<Option<Arc<Integrations>>>,
    identities: RwLock<Option<Arc<crate::identity::IdentityService>>>,
    state: RwLock<Option<LoadedState>>,
    applying: tokio::sync::Mutex<()>,
    loading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    initialized: tokio::sync::OnceCell<()>,
    inputs: Mutex<Option<String>>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}
pub struct LiteLLM {
    locations: Mutex<HashMap<String, Arc<Location>>>,
    http: reqwest::Client,
    user_agent: String,
    bus: Bus,
    cache: Arc<SharedCache>,
    subscribed: std::sync::Once,
    /// Bumped whenever a location's loaded state changes or a location is dropped.
    revision: std::sync::atomic::AtomicU64,
    me: Weak<LiteLLM>,
}
/// The folded `providers.litellm` configuration (`readConfigured`).
#[derive(Default)]
struct Configured {
    settings_base_url: Option<String>,
    settings_api_key: Option<String>,
    headers: IndexMap<String, String>,
    env_names: Vec<String>,
    /// The last configured `identity` naming an entry in `identities`.
    identity: Option<String>,
}
fn read_configured(entries: &[oc_config::schema::Entry]) -> Configured {
    let mut configured = Configured::default();
    for (id, provider) in oc_config::fold::configured_providers(entries) {
        if id.as_str() != oc_ai::catalog::litellm::PROVIDER_ID {
            continue;
        }
        if let Some(settings) = &provider.settings {
            if let Some(base) = settings.rest.get("baseURL").and_then(Value::as_str) {
                configured.settings_base_url = Some(base.to_string());
            }
            if let Some(key) = settings.rest.get("apiKey").and_then(Value::as_str) {
                configured.settings_api_key = Some(key.to_string());
            }
        }
        if let Some(headers) = &provider.headers {
            for (k, v) in headers {
                configured.headers.insert(k.clone(), v.clone());
            }
        }
        if let Some(names) = &provider.env {
            configured.env_names.extend(names.iter().cloned());
        }
        if provider.identity.is_some() {
            configured.identity = provider.identity.clone();
        }
    }
    configured
}
impl Configured {
    /// `requestAuth` (minus the catalog-provider fallback): configured env
    /// names first, then the configured settings key.
    fn request_api_key(&self) -> Option<String> {
        self.env_names
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .filter(|v| !v.is_empty())
            .or_else(|| self.settings_api_key.clone().filter(|v| !v.is_empty()))
    }
}
fn headers_json(headers: &IndexMap<String, String>) -> String {
    serde_json::to_string(&Value::Object(
        headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect(),
    ))
    .unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;
    use oc_config::schema::{Entry, Info};
    use serde_json::json;

    fn entry(identity: Option<&str>) -> Entry {
        let mut provider = json!({"settings": {"baseURL": "https://proxy.example.com"}});
        if let Some(id) = identity {
            provider["identity"] = json!(id);
        }
        let info: Info = serde_json::from_value(json!({
            "providers": { "litellm": provider }
        }))
        .unwrap();
        Entry::document(None, info)
    }

    #[test]
    fn configured_identity_is_the_last_named() {
        let entries = vec![entry(Some("first")), entry(None), entry(Some("second"))];
        assert_eq!(
            read_configured(&entries).identity.as_deref(),
            Some("second")
        );
        let entries = vec![entry(None)];
        assert_eq!(read_configured(&entries).identity, None);
    }
}
mod split1;
