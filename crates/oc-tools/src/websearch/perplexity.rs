//! Perplexity (`plugin/websearch/perplexity.ts`): REST Search API, requires an API key.

use super::http::{TIMEOUT, check_status, required_string, transport_error};
use super::{
    ProviderError, ProviderInfo, SearchProvider, SearchResult, WebSearchStore, js_date_parse,
};
use async_trait::async_trait;
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::sync::Arc;

pub const ENDPOINT: &str = "https://api.perplexity.ai/search";

pub struct PerplexityProvider {
    pub endpoint: String,
    client: reqwest::Client,
    store: Arc<dyn WebSearchStore>,
    user_agent: Arc<RwLock<String>>,
}

impl PerplexityProvider {
    pub fn new(
        client: reqwest::Client,
        store: Arc<dyn WebSearchStore>,
        user_agent: Arc<RwLock<String>>,
    ) -> Self {
        PerplexityProvider {
            endpoint: ENDPOINT.into(),
            client,
            store,
            user_agent,
        }
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

/// `schemaBodyJson(SearchResponse)` mapping (`results[{title, url, snippet, date?}]`).
pub fn decode(body: &str) -> Result<Vec<SearchResult>, String> {
    let value: Value = serde_json::from_str(body).map_err(|e| format!("SyntaxError: {e}"))?;
    let results = value
        .as_object()
        .and_then(|o| o.get("results"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            r#"["results"]
  Expected array"#
                .to_string()
        })?;
    results
        .iter()
        .map(|item| {
            let item = item.as_object().ok_or(
                r#"["results"]
  Expected object"#,
            )?;
            let title = required_string(item, "title")?;
            let url = required_string(item, "url")?;
            let snippet = required_string(item, "snippet")?;
            let published = item
                .get("date")
                .and_then(Value::as_str)
                .and_then(js_date_parse);
            Ok(SearchResult {
                url,
                title: Some(title).filter(|t| !t.is_empty()),
                content: Some(snippet).filter(|c| !c.is_empty()),
                published,
            })
        })
        .collect()
}

#[async_trait]
impl SearchProvider for PerplexityProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "perplexity".into(),
            name: "Perplexity".into(),
        }
    }

    fn requires_key(&self) -> bool {
        true
    }

    async fn execute(&self, query: &str) -> Result<Vec<SearchResult>, ProviderError> {
        let key = self
            .store
            .api_key("perplexity")
            .await
            .ok_or_else(|| ProviderError::new("Perplexity API key required"))?;
        let url = self.endpoint.clone();
        let body = json!({ "query": query, "max_results": 8 });
        let mut request = self
            .client
            .post(&url)
            .header("accept", "application/json")
            .header("User-Agent", self.user_agent.read().clone())
            .header(
                "X-Pplx-Integration",
                format!("opencode/{}", oc_util::version::VERSION),
            )
            .header("Authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(body.to_string());
        for (k, v) in oc_util::trace::headers() {
            request = request.header(k, v);
        }
        let run = async {
            let response = request
                .send()
                .await
                .map_err(|e| transport_error("POST", &url, &e))?;
            check_status(&response, "POST", &url)?;
            let text = response
                .text()
                .await
                .map_err(|e| transport_error("POST", &url, &e))?;
            decode(&text).map_err(ProviderError::new)
        };
        match tokio::time::timeout(TIMEOUT, run).await {
            Ok(result) => result,
            Err(_) => Err(ProviderError::new(
                "Perplexity web search request timed out",
            )),
        }
    }
}
