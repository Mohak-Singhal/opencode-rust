//! OAuth for remote MCP servers (`packages/core/src/mcp/oauth.ts` plus the SDK `auth()`
//! orchestrator it relies on).

pub mod callback;
pub mod connect;
pub mod discovery;
pub mod fetch;
pub mod page;
pub mod refresh;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Map, Value};

use crate::error::McpError;
pub use callback::{AuthorizeHandle, AuthorizeOptions, Submitter, authorize};
pub use connect::{
    ConnectAuth, IdentityTokenError, IdentityTokenSource, connect_provider,
    connect_provider_with_identity,
};
use discovery::{AuthServerMetadata, DiscoveryState, ResourceMetadata};
use fetch::{Body, Fetcher, HttpRequest};

mod credential;
mod endpoints;
mod flow;
mod provider;

use credential::now_ms;
pub use credential::{
    Discovery, client_from_credential, discovery_from_credential, to_credential, to_tokens,
};
#[cfg(test)]
use endpoints::select_auth_method;
pub(crate) use endpoints::token_request;
pub use endpoints::{pkce, start_authorization};
#[cfg(test)]
use flow::determine_scope;
pub use flow::{AuthOptions, AuthResult, auth};
#[cfg(test)]
use provider::select_resource_for;
pub use provider::{Provider, Redirect, configured_discovery, select_resource};

/// Client ID Metadata Document URL used as `client_id` when the AS supports CIMD.
pub const CLIENT_METADATA_URL: &str = "https://opencode.ai/oauth/opencode/client.json";

/// One row of the SQLite `credential` table as far as MCP cares.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredCredential {
    pub id: String,
    pub integration_id: String,
    pub label: String,
    /// The JSON `value` column (`Credential.Value`). For MCP OAuth it has the shape documented on
    /// [`McpCredentialStore`].
    pub value: Value,
}

/// Credential persistence that core implements over the global SQLite `credential` table.
///
/// The `value` stored for an MCP OAuth credential (`Credential.OAuth`, built by `toCredential`):
///
/// ```json
/// { "type": "oauth", "methodID": "mcp_<16hex>",
///   "access": "<access_token>", "refresh": "<refresh_token or ''>",
///   "expires": 1730000000000,            // epoch ms = now + expires_in*1000; 0 = non-expiring
///   "metadata": { "serverUrl": "<config url>", "tokenType": "Bearer",
///                 "scope": "...",          // optional
///                 "issuer": "...",         // optional, the authorization server issuer
///                 "discovery": { "authorizationServer": "...", "resource": "..." },  // optional
///                 "client": { "client_id": "...", "client_secret": "...", "issuer": "...", ... } } }
/// ```
///
/// `metadata.client` is the (dynamically registered / CIMD) client information as returned by
/// the authorization server, stamped with `issuer`. `metadata.discovery` is where the login found its
/// authorization server and which resource it named, so a refresh need not discover them (absent when
/// `oauth.auth_server_metadata_url` is configured: that document is read on every refresh).
#[async_trait]
pub trait McpCredentialStore: Send + Sync {
    /// All credentials of an integration in list order; MCP uses the last one (`list().at(-1)`).
    async fn list(&self, integration_id: &str) -> anyhow::Result<Vec<StoredCredential>>;
    async fn get(&self, id: &str) -> anyhow::Result<Option<StoredCredential>>;
    /// Creates a credential row and returns its id.
    async fn create(
        &self,
        integration_id: &str,
        label: &str,
        value: Value,
    ) -> anyhow::Result<String>;
    async fn update(&self, id: &str, value: Value) -> anyhow::Result<()>;
    async fn remove(&self, id: &str) -> anyhow::Result<()>;
    /// Where the cross-process `credential-refresh:<id>` locks live (`<state>/locks`), shared with every process
    /// using the same database. `None` refreshes under the in-process share only.
    fn lock_root(&self) -> Option<std::path::PathBuf> {
        None
    }
}

/// In-memory [`McpCredentialStore`] (tests and embedders without a database).
#[derive(Default)]
pub struct MemoryCredentialStore {
    rows: Mutex<Vec<StoredCredential>>,
}

#[async_trait]
impl McpCredentialStore for MemoryCredentialStore {
    async fn list(&self, integration_id: &str) -> anyhow::Result<Vec<StoredCredential>> {
        Ok(self
            .rows
            .lock()
            .iter()
            .filter(|r| r.integration_id == integration_id)
            .cloned()
            .collect())
    }
    async fn get(&self, id: &str) -> anyhow::Result<Option<StoredCredential>> {
        Ok(self.rows.lock().iter().find(|r| r.id == id).cloned())
    }
    async fn create(
        &self,
        integration_id: &str,
        label: &str,
        value: Value,
    ) -> anyhow::Result<String> {
        let id = format!("cred_{}", uuid::Uuid::new_v4().simple());
        self.rows.lock().push(StoredCredential {
            id: id.clone(),
            integration_id: integration_id.to_string(),
            label: label.to_string(),
            value,
        });
        Ok(id)
    }
    async fn update(&self, id: &str, value: Value) -> anyhow::Result<()> {
        if let Some(row) = self.rows.lock().iter_mut().find(|r| r.id == id) {
            row.value = value;
        }
        Ok(())
    }
    async fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.rows.lock().retain(|r| r.id != id);
        Ok(())
    }
}

/// `integrationID = methodID = "mcp_" + sha1(name + "\0" + url).hex.slice(0,16)`.
pub fn integration_id(name: &str, url: &str) -> String {
    use sha1::Digest as _;
    let mut hasher = sha1::Sha1::new();
    hasher.update(name.as_bytes());
    hasher.update([0u8]);
    hasher.update(url.as_bytes());
    let hex = hex::encode(hasher.finalize());
    format!("mcp_{}", &hex[..16])
}

/// SDK `StoredOAuthTokens`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tokens {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: Option<f64>,
    pub scope: Option<String>,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub issuer: Option<String>,
}

impl Tokens {
    /// `OAuthTokensSchema` (strips unknown keys; `expires_in` is coerced to a number).
    pub fn parse(value: &Value) -> Result<Self, McpError> {
        let obj = value
            .as_object()
            .ok_or_else(|| McpError::other("Invalid OAuth tokens: expected object"))?;
        let s = |k: &str| obj.get(k).and_then(Value::as_str).map(String::from);
        let access_token = s("access_token")
            .ok_or_else(|| McpError::other("Invalid OAuth tokens: access_token"))?;
        let token_type =
            s("token_type").ok_or_else(|| McpError::other("Invalid OAuth tokens: token_type"))?;
        let expires_in = match obj.get("expires_in") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(t)) => t.trim().parse::<f64>().ok(),
            Some(_) => None,
        };
        Ok(Self {
            access_token,
            token_type,
            expires_in,
            scope: s("scope"),
            refresh_token: s("refresh_token"),
            id_token: s("id_token"),
            issuer: None,
        })
    }
}

/// The provider's token/client/verifier storage (`McpOAuth.Store`).
#[async_trait]
pub trait TokenStore: Send + Sync {
    async fn tokens(&self) -> Result<Option<Tokens>, McpError>;
    async fn save_tokens(&self, tokens: Tokens) -> Result<(), McpError>;
    async fn client_information(&self) -> Result<Option<Map<String, Value>>, McpError>;
    async fn save_client_information(&self, info: Map<String, Value>) -> Result<(), McpError>;
    async fn code_verifier(&self) -> Result<Option<String>, McpError>;
    async fn save_code_verifier(&self, verifier: String) -> Result<(), McpError>;
    /// `invalidateCredentials`; `None` when the provider does not implement it.
    async fn invalidate(&self, _scope: &str) -> Option<Result<(), McpError>> {
        None
    }
}

/// `memoryStore()`.
#[derive(Default)]
pub struct MemoryStore {
    tokens: Mutex<Option<Tokens>>,
    client: Mutex<Option<Map<String, Value>>>,
    verifier: Mutex<Option<String>>,
}

#[async_trait]
impl TokenStore for MemoryStore {
    async fn tokens(&self) -> Result<Option<Tokens>, McpError> {
        Ok(self.tokens.lock().clone())
    }
    async fn save_tokens(&self, tokens: Tokens) -> Result<(), McpError> {
        *self.tokens.lock() = Some(tokens);
        Ok(())
    }
    async fn client_information(&self) -> Result<Option<Map<String, Value>>, McpError> {
        Ok(self.client.lock().clone())
    }
    async fn save_client_information(&self, info: Map<String, Value>) -> Result<(), McpError> {
        *self.client.lock() = Some(info);
        Ok(())
    }
    async fn code_verifier(&self) -> Result<Option<String>, McpError> {
        Ok(self.verifier.lock().clone())
    }
    async fn save_code_verifier(&self, verifier: String) -> Result<(), McpError> {
        *self.verifier.lock() = Some(verifier);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
