//! Pool keys: what tells one shared connection apart from another.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::ServerConfig;
use crate::link::AuthProvider;
use crate::types::ClientInfo;

/// What one start selected: what tells this connection apart from every other one to the same server (see
/// [`key`]), and the OAuth provider to open it with. Both come from one credential selection, so a slot's key and the
/// account it connects as can't disagree.
#[derive(Clone)]
pub struct Selection {
    pub key: String,
    pub auth_provider: AuthProvider,
}

/// Runs once per start (`select`).
pub type Select = Arc<dyn Fn() -> BoxFuture<'static, Selection> + Send + Sync>;

/// What [`key`] reads.
pub struct KeyInput<'a> {
    pub config: &'a ServerConfig,
    /// Local only: the directory the server runs in, as [`crate::connection::resolve_cwd`] resolves it for the spawn.
    pub cwd: Option<&'a std::path::Path>,
    /// The active OAuth credential's ID, which a token refresh keeps and a sign-in replaces.
    pub credential: Option<&'a str>,
    pub client_info: Option<&'a ClientInfo>,
    pub mcp_events: bool,
    pub mcp_skills: bool,
}

/// `SharedCache.fingerprint`: never a raw secret in a key.
fn fingerprint(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))[..16].to_string()
}

fn fingerprint_map(map: Option<&indexmap::IndexMap<String, String>>) -> Value {
    match map {
        None => Value::Null,
        Some(map) => {
            let mut entries: Vec<(&String, &String)> = map.iter().collect();
            entries.sort_by(|a, b| crate::manager::locale_cmp(a.0, b.0));
            let pairs: Vec<Value> = entries.into_iter().map(|(k, v)| json!([k, v])).collect();
            json!(fingerprint(&Value::Array(pairs).to_string()))
        }
    }
}

/// `McpPool.key`: everything that could make two connections behave differently, so only identical ones are shared.
/// The server's name is left out; each Location keeps its own. Secrets appear only as fingerprints.
pub fn key(input: &KeyInput<'_>) -> String {
    let config = input.config;
    let protocol = config
        .protocol()
        .map(|p| json!(p.as_str()))
        .unwrap_or(Value::Null);
    let timeout = config
        .timeout()
        .map(|t| serde_json::to_value(t).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let client_info = input
        .client_info
        .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let common = [
        protocol,
        timeout,
        client_info,
        json!(input.mcp_events),
        json!(input.mcp_skills),
    ];
    let mut parts = match config {
        ServerConfig::Remote(remote) => {
            let oauth = match &remote.oauth {
                None => Value::Null,
                Some(crate::config::OAuthSetting::Disabled) => json!(false),
                Some(crate::config::OAuthSetting::Config(oauth)) => {
                    let mut value = serde_json::to_value(oauth).unwrap_or(Value::Null);
                    value["client_secret"] = oauth
                        .client_secret
                        .as_deref()
                        .map(|s| json!(fingerprint(s)))
                        .unwrap_or(Value::Null);
                    value
                }
            };
            vec![
                json!("remote"),
                json!(remote.url),
                fingerprint_map(remote.headers.as_ref()),
                oauth,
                // A remote server's URL gains ?codemode=false unless Code Mode is off.
                json!(remote.codemode != Some(false)),
                input.credential.map(|c| json!(c)).unwrap_or(Value::Null),
            ]
        }
        // Only Locations on this host share local servers, so the execution plane is always the host.
        ServerConfig::Local(local) => vec![
            json!("local"),
            json!("host"),
            json!(local.command),
            input
                .cwd
                .map(|c| json!(c.display().to_string()))
                .unwrap_or(Value::Null),
            fingerprint_map(local.environment.as_ref()),
        ],
    };
    parts.extend(common);
    Value::Array(parts).to_string()
}
