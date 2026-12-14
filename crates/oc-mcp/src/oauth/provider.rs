//! The OAuth client provider: redirect settings, client metadata, token/verifier access and
//! protected-resource selection.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use url::Url;

use crate::config::RemoteConfig;
use crate::error::McpError;

use super::{
    AuthServerMetadata, DiscoveryState, Fetcher, HttpRequest, ResourceMetadata, TokenStore, Tokens,
    discovery,
};

/// Redirect settings for an interactive authorization attempt.
pub struct Redirect {
    /// The redirect URI the token exchange repeats: the loopback host the browser came back on.
    pub url: Arc<Mutex<String>>,
    /// The redirect URIs registered for the client (`redirect_uris`).
    pub registered: Vec<String>,
    pub state: String,
    /// Captures the authorization URL (`open`).
    pub open: Box<dyn Fn(Url) + Send + Sync>,
}

/// `McpOAuth.provider(...)`: the SDK `OAuthClientProvider` used for one server.
pub struct Provider {
    pub config: RemoteConfig,
    pub(super) store: Arc<dyn TokenStore>,
    redirect: Option<Redirect>,
    pub(super) client_metadata_url: Option<String>,
    discovery: tokio::sync::Mutex<Option<DiscoveryState>>,
    redirect_url: Arc<Mutex<String>>,
    identity: Url,
    static_client: Option<Map<String, Value>>,
    fetch: Fetcher,
}

impl Provider {
    pub fn new(
        config: RemoteConfig,
        store: Arc<dyn TokenStore>,
        redirect: Option<Redirect>,
        client_metadata_url: Option<String>,
        discovery: Option<DiscoveryState>,
        fetch: Fetcher,
    ) -> Result<Self, McpError> {
        let oauth = config.oauth_config().cloned();
        let static_client = oauth.as_ref().and_then(|o| o.client_id.clone()).map(|id| {
            let mut m = Map::new();
            m.insert("client_id".into(), json!(id));
            if let Some(secret) = oauth.as_ref().and_then(|o| o.client_secret.clone()) {
                m.insert("client_secret".into(), json!(secret));
            }
            m
        });
        // A missing redirectUrl selects the client-credentials grant in the SDK, so connect still names one.
        let redirect_url = redirect.as_ref().map(|r| r.url.clone()).unwrap_or_else(|| {
            Arc::new(Mutex::new(
                oauth
                    .as_ref()
                    .and_then(|o| o.redirect_uri.clone())
                    .unwrap_or_else(|| "http://127.0.0.1/callback".to_string()),
            ))
        });
        let mut identity = Url::parse(&config.url)
            .map_err(|_| McpError::other(format!("Invalid URL: {}", config.url)))?;
        identity.set_fragment(None);
        Ok(Self {
            config,
            store,
            redirect,
            client_metadata_url,
            discovery: tokio::sync::Mutex::new(discovery),
            redirect_url,
            identity,
            static_client,
            fetch,
        })
    }

    pub fn redirect_url(&self) -> String {
        self.redirect_url.lock().clone()
    }

    pub fn store(&self) -> &Arc<dyn TokenStore> {
        &self.store
    }

    fn refuse(&self, what: &str) -> McpError {
        McpError::Unauthorized(format!(
            "MCP server \"{}\" requires {}",
            self.config.url, what
        ))
    }

    pub async fn discovery_state(&self) -> Result<Option<DiscoveryState>, McpError> {
        let mut guard = self.discovery.lock().await;
        if guard.is_none() {
            *guard = configured_discovery(&self.config, &self.fetch).await?;
        }
        Ok(guard.clone())
    }

    pub async fn save_discovery_state(&self, state: DiscoveryState) {
        *self.discovery.lock().await = Some(state);
    }

    /// `validateResourceURL`.
    pub fn validate_resource_url(&self, resource: Option<&str>) -> Result<Url, McpError> {
        select_resource_for(&self.identity, resource)
    }

    /// `clientMetadata` (RFC 7591 body before SDK defaults).
    pub fn client_metadata(&self) -> Map<String, Value> {
        let oauth = self.config.oauth_config();
        let mut m = Map::new();
        let registered = match &self.redirect {
            Some(redirect) => redirect.registered.clone(),
            None => vec![self.redirect_url()],
        };
        m.insert("redirect_uris".into(), json!(registered));
        m.insert("client_name".into(), json!("opencode"));
        m.insert("client_uri".into(), json!("https://opencode.ai"));
        m.insert(
            "logo_uri".into(),
            json!("https://opencode.ai/web-app-manifest-512x512.png"),
        );
        m.insert(
            "grant_types".into(),
            json!(["authorization_code", "refresh_token"]),
        );
        m.insert("response_types".into(), json!(["code"]));
        let has_secret = self
            .static_client
            .as_ref()
            .is_some_and(|c| c.contains_key("client_secret"));
        m.insert(
            "token_endpoint_auth_method".into(),
            json!(if has_secret {
                "client_secret_post"
            } else {
                "none"
            }),
        );
        if let Some(scope) = oauth
            .and_then(|o| o.scope.clone())
            .filter(|s| !s.is_empty())
        {
            m.insert("scope".into(), json!(scope));
        }
        m
    }

    pub async fn client_information(&self) -> Result<Option<Map<String, Value>>, McpError> {
        if let Some(client) = &self.static_client {
            return Ok(Some(client.clone()));
        }
        let stored = self.store.client_information().await?;
        if stored.is_none() && self.redirect.is_none() {
            return Err(self.refuse("a login before it can register a client"));
        }
        Ok(stored)
    }

    pub async fn tokens(&self) -> Result<Option<Tokens>, McpError> {
        self.store.tokens().await
    }

    pub fn redirect_to_authorization(&self, url: Url) -> Result<(), McpError> {
        let Some(redirect) = &self.redirect else {
            return Err(self.refuse("user authorization"));
        };
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(McpError::other(format!(
                "MCP server \"{}\" returned a {}: authorization URL; only http and https are supported",
                self.config.url,
                url.scheme()
            )));
        }
        (redirect.open)(url);
        Ok(())
    }

    pub async fn code_verifier(&self) -> Result<String, McpError> {
        self.store
            .code_verifier()
            .await?
            .ok_or_else(|| McpError::other("Missing PKCE code verifier for MCP OAuth flow"))
    }

    pub(super) fn state(&self) -> Option<String> {
        self.redirect.as_ref().map(|r| r.state.clone())
    }
}

/// `selectResource`: the SDK sends no RFC 8707 resource when the server publishes no resource metadata; some
/// authorization servers require one, so fall back to the configured URL.
pub fn select_resource(config: &RemoteConfig, resource: Option<&str>) -> Result<Url, McpError> {
    let mut identity = Url::parse(&config.url)
        .map_err(|_| McpError::other(format!("Invalid URL: {}", config.url)))?;
    identity.set_fragment(None);
    select_resource_for(&identity, resource)
}

pub(super) fn select_resource_for(identity: &Url, resource: Option<&str>) -> Result<Url, McpError> {
    let Some(resource) = resource else {
        return Ok(identity.clone());
    };
    let mut canonical =
        Url::parse(resource).map_err(|_| McpError::other(format!("Invalid URL: {resource}")))?;
    if !discovery::check_resource_allowed(identity, &canonical) {
        return Err(McpError::other(format!(
            "Protected resource {resource} does not cover {identity}"
        )));
    }
    // The transport adds `codemode=false` when dialing and some servers echo that query back as the protected
    // resource. Strip only that transport parameter. Keep the published resource's other query parameters, and do
    // not copy unrelated query parameters from the configured URL into a queryless published resource.
    let same_resource_path =
        canonical.origin() == identity.origin() && canonical.path() == identity.path();
    let echoed_codemode = canonical.query_pairs().any(|(key, _)| key == "codemode");
    let configured_codemode = identity.query_pairs().any(|(key, _)| key == "codemode");
    if same_resource_path && echoed_codemode && !configured_codemode {
        let remaining: Vec<(String, String)> = canonical
            .query_pairs()
            .filter(|(key, _)| key != "codemode")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        canonical.set_query(None);
        if !remaining.is_empty() {
            canonical.query_pairs_mut().extend_pairs(remaining);
        }
    }
    Ok(canonical)
}

/// `configuredDiscovery`: a configured `auth_server_metadata_url` stands in for RFC 9728 discovery.
pub async fn configured_discovery(
    config: &RemoteConfig,
    fetch: &Fetcher,
) -> Result<Option<DiscoveryState>, McpError> {
    let Some(url) = config
        .oauth_config()
        .and_then(|o| o.auth_server_metadata_url.clone())
    else {
        return Ok(None);
    };
    let url = Url::parse(&url).map_err(|_| McpError::other(format!("Invalid URL: {url}")))?;
    let response = fetch
        .fetch(HttpRequest::get(url).header("accept", "application/json"))
        .await?;
    if !response.ok() {
        return Err(McpError::other(format!(
            "HTTP {} trying to load OAuth authorization server metadata",
            response.status
        )));
    }
    let body = response.json()?;
    let metadata = AuthServerMetadata::parse_oauth(body.clone())
        .or_else(|_| AuthServerMetadata::parse_oidc(body))?;
    let server_url = Url::parse(&config.url)
        .map_err(|_| McpError::other(format!("Invalid URL: {}", config.url)))?;
    let mut resource = Map::new();
    resource.insert(
        "resource".into(),
        json!(discovery::resource_url_from_server_url(&server_url).to_string()),
    );
    Ok(Some(DiscoveryState {
        authorization_server_url: metadata.issuer().to_string(),
        resource_metadata_url: None,
        resource_metadata: Some(ResourceMetadata(resource)),
        authorization_server_metadata: Some(metadata),
    }))
}
