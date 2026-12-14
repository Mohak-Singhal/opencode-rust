//! Conversion between stored MCP OAuth credentials (`Credential.Value`) and tokens, client
//! information and discovery state.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use super::Tokens;

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Where the login found its authorization server and which resource it named (`metadata.discovery`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub authorization_server: String,
    pub resource: String,
}

impl Discovery {
    fn to_json(&self) -> Value {
        json!({"authorizationServer": self.authorization_server, "resource": self.resource})
    }
}

/// `discoveryFromCredential`: both fields must be strings, else there is none.
pub fn discovery_from_credential(credential: &Value) -> Option<Discovery> {
    let discovery = credential.get("metadata")?.get("discovery")?;
    Some(Discovery {
        authorization_server: discovery.get("authorizationServer")?.as_str()?.to_string(),
        resource: discovery.get("resource")?.as_str()?.to_string(),
    })
}

/// `toCredential`.
pub fn to_credential(
    method_id: &str,
    server_url: &str,
    tokens: &Tokens,
    client: Option<&Map<String, Value>>,
    discovery: Option<&Discovery>,
) -> Value {
    let mut metadata = Map::new();
    metadata.insert("serverUrl".into(), json!(server_url));
    metadata.insert("tokenType".into(), json!(tokens.token_type));
    if let Some(scope) = tokens.scope.as_ref().filter(|s| !s.is_empty()) {
        metadata.insert("scope".into(), json!(scope));
    }
    if let Some(issuer) = tokens.issuer.as_ref().filter(|s| !s.is_empty()) {
        metadata.insert("issuer".into(), json!(issuer));
    }
    if let Some(discovery) = discovery {
        metadata.insert("discovery".into(), discovery.to_json());
    }
    if let Some(client) = client {
        metadata.insert("client".into(), Value::Object(client.clone()));
    }
    let expires = match tokens.expires_in {
        Some(e) if e != 0.0 && !e.is_nan() => (now_ms() as f64 + e * 1000.0) as u64,
        _ => 0,
    };
    json!({
        "type": "oauth",
        "methodID": method_id,
        "access": tokens.access_token,
        "refresh": tokens.refresh_token.clone().unwrap_or_default(),
        "expires": expires,
        "metadata": Value::Object(metadata),
    })
}

/// `toTokens` (`oauth.ts:260-270`).
pub fn to_tokens(credential: &Value) -> Tokens {
    let metadata = credential.get("metadata").cloned().unwrap_or(Value::Null);
    let refresh = credential
        .get("refresh")
        .and_then(Value::as_str)
        .unwrap_or("");
    let expires = credential
        .get("expires")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Tokens {
        access_token: credential
            .get("access")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        token_type: metadata
            .get("tokenType")
            .and_then(Value::as_str)
            .unwrap_or("Bearer")
            .to_string(),
        refresh_token: (!refresh.is_empty()).then(|| refresh.to_string()),
        expires_in: (expires != 0).then(|| {
            ((expires as f64 - now_ms() as f64) / 1000.0)
                .floor()
                .max(0.0)
        }),
        scope: metadata
            .get("scope")
            .and_then(Value::as_str)
            .map(String::from),
        issuer: metadata
            .get("issuer")
            .and_then(Value::as_str)
            .map(String::from),
        id_token: None,
    }
}

/// `clientFromCredential`.
pub fn client_from_credential(credential: &Value) -> Option<Map<String, Value>> {
    credential
        .get("metadata")?
        .get("client")?
        .as_object()
        .cloned()
}
