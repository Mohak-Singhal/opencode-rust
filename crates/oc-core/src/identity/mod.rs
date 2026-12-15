//! Company identities (`core/src/identity.ts` + `identity/oidc.ts`, 2.5.1):
//! named OIDC sign-ins and token commands whose tokens providers and remote
//! MCP servers send as bearer credentials. Resolution is per request and
//! fail-closed: no fallback to any other credential.

pub use authorize::IdentityOidcMethod;
mod authorize;
mod command;
mod oidc;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use indexmap::IndexMap;
use oc_ai::credentials::store::CredentialStore;
use oc_ai::credentials::{CredentialValue, OAuthValue};
use oc_config::schema::{Entry, IdentityInfo};
use parking_lot::Mutex;
use serde_json::{Map, Value};

/// Renew this close to expiry, like MCP OAuth (30 s).
const REFRESH_AHEAD_MS: i64 = 30_000;
/// How long a command's token without `expires_at` is used before re-running.
const COMMAND_TTL_MS: i64 = 5 * 60_000;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const COMMAND_MAX_OUTPUT: usize = 1024 * 1024;
const DEFAULT_SCOPE: &str = "openid";
/// Opaque access tokens are renewed hourly while a refresh token exists.
const UNKNOWN_LIFETIME_MS: i64 = 60 * 60 * 1000;

/// The method ID an `oidc` identity's credentials carry.
pub const METHOD: &str = "oidc";

/// The integration that holds an identity's credentials (`identity:<id>`):
/// its own namespace, so an identity named like a provider never reads or
/// replaces that integration's credentials.
pub fn integration_id(id: &str) -> String {
    format!("identity:{id}")
}

/// Identity resolution failures (upstream's tagged errors, messages verbatim).
#[derive(Debug, Clone, PartialEq)]
pub enum IdentityError {
    NotFound {
        identity: String,
    },
    SignInRequired {
        identity: String,
        name: String,
        reason: Option<String>,
    },
    Token {
        identity: String,
        name: String,
        detail: String,
    },
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { identity } => write!(
                f,
                "Identity \"{identity}\" isn't defined. Add it to \"identities\" in your config."
            ),
            Self::SignInRequired {
                identity: _,
                name,
                reason,
            } => {
                let prefix = reason
                    .as_ref()
                    .map(|r| format!("{r}. "))
                    .unwrap_or_default();
                write!(f, "{prefix}Sign in to {name} in /connect.")
            }
            Self::Token {
                identity: _,
                name,
                detail,
            } => write!(f, "Could not get a token for {name}: {detail}"),
        }
    }
}

impl std::error::Error for IdentityError {}

/// Identities from every config document, a later document replacing an
/// earlier one's identity of the same ID.
pub fn configured(entries: &[Entry]) -> IndexMap<String, IdentityInfo> {
    let mut out: IndexMap<String, IdentityInfo> = IndexMap::new();
    for entry in entries {
        let Entry::Document {
            info, integration, ..
        } = entry
        else {
            continue;
        };
        if integration.is_some() {
            continue;
        }
        if let Some(identities) = &info.identities {
            for (id, info) in identities {
                out.insert(id.clone(), info.clone());
            }
        }
    }
    out
}

/// The identity ids header values reference as `{identity:<id>}`.
pub fn referenced(headers: Option<&IndexMap<String, String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(headers) = headers else { return out };
    for value in headers.values() {
        let mut rest = value.as_str();
        while let Some(start) = rest.find("{identity:") {
            let after = &rest[start + "{identity:".len()..];
            let Some(end) = after.find('}') else { break };
            let id = &after[..end];
            if !out.iter().any(|seen| seen == id) {
                out.push(id.to_string());
            }
            rest = &after[end + 1..];
        }
    }
    out
}

/// Sends `token` as the bearer token, replacing any `Authorization` header.
pub fn bearer(headers: Option<&IndexMap<String, String>>, token: &str) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> = headers
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("authorization"))
        .collect();
    out.insert("Authorization".to_string(), format!("Bearer {token}"));
    out
}

/// Whether a credential is a sign-in for this identity: made by its OAuth
/// method for the same issuer and client.
pub fn owns(identity: &IdentityInfo, value: &CredentialValue) -> bool {
    let IdentityInfo::Oidc {
        issuer, client_id, ..
    } = identity
    else {
        return false;
    };
    let CredentialValue::Oauth {
        method_id,
        metadata,
        ..
    } = value
    else {
        return false;
    };
    if method_id != METHOD {
        return false;
    }
    let meta = metadata.as_ref();
    let meta_issuer = meta
        .and_then(|m| m.get("issuer"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta_client = meta
        .and_then(|m| m.get("client_id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    meta_issuer.trim_end_matches('/') == issuer.trim_end_matches('/')
        && meta_client == client_id.as_str()
}

/// The credential a refused refresh leaves: still selected, so no other
/// account takes over, but unusable.
fn invalidated(value: &OAuthValue) -> OAuthValue {
    let mut metadata = value.metadata.clone().unwrap_or_default();
    metadata.insert("rejected".into(), Value::Bool(true));
    OAuthValue {
        method_id: value.method_id.clone(),
        access: String::new(),
        refresh: String::new(),
        expires: 0,
        metadata: Some(metadata),
    }
}

pub(crate) fn jwt_claims(jwt: &str) -> Option<Map<String, Value>> {
    let segment = jwt.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(segment)
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    serde_json::from_str::<Map<String, Value>>(&text).ok()
}

/// The `exp` claim of a JWT in milliseconds, not verified.
pub fn expiry(jwt: &str) -> Option<i64> {
    let exp = jwt_claims(jwt)?.get("exp")?.as_f64()?;
    Some((exp * 1000.0) as i64)
}

fn oauth_value(value: &CredentialValue) -> Option<OAuthValue> {
    match value {
        CredentialValue::Oauth {
            method_id,
            refresh,
            access,
            expires,
            metadata,
        } => Some(OAuthValue {
            method_id: method_id.clone(),
            refresh: refresh.clone(),
            access: access.clone(),
            expires: *expires,
            metadata: metadata.clone(),
        }),
        _ => None,
    }
}

pub(super) enum RefreshFailure {
    Rejected(String),
    Failed(String),
}

struct CachedCommand {
    command: String,
    token: String,
    expires: i64,
}

/// Per-location identity token resolution over the global credential store.
pub struct IdentityService {
    store: Arc<dyn CredentialStore>,
    http: reqwest::Client,
    command_cache: Mutex<HashMap<String, CachedCommand>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl IdentityService {
    pub fn new(store: Arc<dyn CredentialStore>) -> Arc<Self> {
        Arc::new(Self {
            store,
            http: oc_util::http::client(),
            command_cache: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
        })
    }

    fn lock_for(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// The identity configured under `id`, or `None` when there is none or
    /// the identities flag is off.
    pub fn get(&self, entries: &[Entry], flag_on: bool, id: &str) -> Option<IdentityInfo> {
        if !flag_on {
            return None;
        }
        configured(entries).get(id).cloned()
    }

    /// A current token for one identity, renewed when about to expire.
    pub async fn token(
        &self,
        entries: &[Entry],
        flag_on: bool,
        id: &str,
    ) -> Result<String, IdentityError> {
        let Some(identity) = self.get(entries, flag_on, id) else {
            return Err(IdentityError::NotFound {
                identity: id.to_string(),
            });
        };
        match &identity {
            IdentityInfo::Command { .. } => {
                let lock = self.lock_for(id);
                let _guard = lock.lock().await;
                self.command_token(id, &identity).await
            }
            IdentityInfo::Oidc { .. } => self.oidc_token(id, &identity).await,
        }
    }

    /// Replaces each `{identity:<id>}` in header values with that identity's
    /// current token. Flag off: headers pass through unchanged.
    pub async fn headers(
        &self,
        entries: &[Entry],
        flag_on: bool,
        headers: Option<&IndexMap<String, String>>,
    ) -> Result<Option<IndexMap<String, String>>, IdentityError> {
        let Some(headers) = headers else {
            return Ok(None);
        };
        if !flag_on {
            return Ok(Some(headers.clone()));
        }
        let ids = referenced(Some(headers));
        if ids.is_empty() {
            return Ok(Some(headers.clone()));
        }
        let mut tokens: HashMap<String, String> = HashMap::new();
        for id in &ids {
            tokens.insert(id.clone(), self.token(entries, flag_on, id).await?);
        }
        let mut out = IndexMap::new();
        for (key, value) in headers {
            let mut replaced = value.clone();
            for (id, token) in &tokens {
                replaced = replaced.replace(&format!("{{identity:{id}}}"), token);
            }
            out.insert(key.clone(), replaced);
        }
        Ok(Some(out))
    }

    fn sign_in_required(
        identity: &IdentityInfo,
        id: &str,
        reason: Option<String>,
    ) -> IdentityError {
        IdentityError::SignInRequired {
            identity: id.to_string(),
            name: identity.name().to_string(),
            reason,
        }
    }

    fn token_error(identity: &IdentityInfo, id: &str, detail: String) -> IdentityError {
        IdentityError::Token {
            identity: id.to_string(),
            name: identity.name().to_string(),
            detail,
        }
    }
}

fn to_credential_value(value: &OAuthValue) -> CredentialValue {
    CredentialValue::Oauth {
        method_id: value.method_id.clone(),
        refresh: value.refresh.clone(),
        access: value.access.clone(),
        expires: value.expires,
        metadata: value.metadata.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn referenced_bearer_and_owns() {
        let mut headers = IndexMap::new();
        headers.insert(
            "X-IdP".into(),
            "Bearer {identity:acme} {identity:acme}".into(),
        );
        headers.insert("X-Other".into(), "{identity:globex} {identity:acme}".into());
        assert_eq!(
            referenced(Some(&headers)),
            vec!["acme".to_string(), "globex".to_string()]
        );
        assert!(referenced(None).is_empty());
        let mut out = IndexMap::new();
        out.insert("authorization".into(), "Bearer old".into());
        out.insert("X-Keep".into(), "1".into());
        let bearer_headers = bearer(Some(&out), "tok");
        assert_eq!(bearer_headers.len(), 2);
        assert_eq!(bearer_headers.get("Authorization").unwrap(), "Bearer tok");
        assert_eq!(bearer_headers.get("X-Keep").unwrap(), "1");

        let identity = IdentityInfo::Oidc {
            name: "Acme".into(),
            issuer: "https://idp.example.com/".into(),
            client_id: "opencode".into(),
            client_secret: None,
            scope: None,
            token: None,
            callback_port: None,
            redirect_uri: None,
        };
        let value = CredentialValue::Oauth {
            method_id: METHOD.into(),
            refresh: "r".into(),
            access: "a".into(),
            expires: 1,
            metadata: Some(
                serde_json::json!({"issuer": "https://idp.example.com", "client_id": "opencode"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        };
        assert!(owns(&identity, &value));
        let other = IdentityInfo::Command {
            name: "CLI".into(),
            command: vec!["true".into()],
        };
        assert!(!owns(&other, &value));
    }

    #[test]
    fn jwt_expiry_and_command_output() {
        // {"exp":2000000000} payload, unsigned segment is enough for the claim read.
        let jwt = "eyJhbGciOiJub25lIn0.eyJleHAiOjIwMDAwMDAwMDB9.sig";
        assert_eq!(expiry(jwt), Some(2_000_000_000_000));
        assert_eq!(expiry("not-a-jwt"), None);
    }
}
