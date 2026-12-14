//! Plugin-supplied web search providers and the configured selection.

use super::super::Plugins;
use super::oauth::flow_error;
use async_trait::async_trait;
use oc_plugin::LocationRef;
use serde_json::json;
use std::sync::{Arc, Weak};

/// The location config's `websearch` selection (`opencode.config.websearch`): `false` disables,
/// `"random"`, or a provider id.
pub fn config_websearch_selection(
    entries: &[oc_config::schema::Entry],
) -> Option<oc_tools::websearch::Selection> {
    use oc_tools::websearch::Selection;
    oc_config::fold::websearch(entries).map(|w| match w {
        None => Selection::Disabled,
        Some("random") => Selection::Random,
        Some(p) => Selection::Provider(p.to_string()),
    })
}

/// A built-in web search provider a plugin registered under another id or name.
pub(in super::super) struct RenamedSearch {
    pub(in super::super) inner: Arc<dyn oc_tools::websearch::SearchProvider>,
    pub(in super::super) info: oc_tools::websearch::ProviderInfo,
}

#[async_trait]
impl oc_tools::websearch::SearchProvider for RenamedSearch {
    fn info(&self) -> oc_tools::websearch::ProviderInfo {
        self.info.clone()
    }

    async fn execute(
        &self,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, oc_tools::websearch::ProviderError> {
        self.inner.execute(query).await
    }
}

/// A web search provider registered by a plugin.
pub(in super::super) struct PluginSearch {
    pub(in super::super) plugins: Weak<Plugins>,
    pub(in super::super) key: String,
    pub(in super::super) info: oc_tools::websearch::ProviderInfo,
    pub(in super::super) handle: String,
}

#[async_trait]
impl oc_tools::websearch::SearchProvider for PluginSearch {
    fn info(&self) -> oc_tools::websearch::ProviderInfo {
        self.info.clone()
    }

    async fn execute(
        &self,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, oc_tools::websearch::ProviderError> {
        use oc_tools::websearch::ProviderError;
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| ProviderError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| ProviderError::new("Plugin host is not running"))?
            .clone();
        let out = host
            .invoke(
                &LocationRef::new(self.key.clone()),
                &self.handle,
                vec![json!({ "query": query })],
                None,
            )
            .await
            .map_err(|e| ProviderError::new(flow_error(e).message))?;
        serde_json::from_value(out).map_err(|e| ProviderError::new(e.to_string()))
    }
}
