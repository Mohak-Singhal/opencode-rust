//! MCP configuration model (`packages/schema/src/mcp.ts`, `packages/schema/src/config/mcp.ts`),
//! the config-document merge done by `opencode.config.mcp` (`packages/core/src/config/plugin/mcp.ts`),
//! the built-in `opencode.mcp.codemode.defaults` plugin and the v1 → v2 server migration
//! (`packages/core/src/v1/config/migrate.ts:79-104`).
//!
//! Field order of every struct matches the upstream schema so serialized JSON keeps the same key
//! order.

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default `timeout.startup` (`client.ts:34`).
pub const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 30_000;
/// Default `timeout.catalog` (`client.ts:35`).
pub const DEFAULT_CATALOG_TIMEOUT_MS: u64 = 30_000;
/// Default `timeout.execution`: 12 hours (`client.ts:36`).
pub const DEFAULT_EXECUTION_TIMEOUT_MS: u64 = 12 * 60 * 60 * 1_000;

/// `Mcp.TimeoutConfig`: every field an optional positive int in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutConfig {
    /// Maximum time in milliseconds to establish and initialize the MCP server.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "positive"
    )]
    pub startup: Option<u64>,
    /// Maximum time in milliseconds to wait for MCP discovery requests such as tools/list and prompts/list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "positive"
    )]
    pub catalog: Option<u64>,
    /// Maximum time in milliseconds to wait for MCP tool and prompt execution.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "positive"
    )]
    pub execution: Option<u64>,
}

impl TimeoutConfig {
    pub fn startup_ms(timeout: Option<&TimeoutConfig>) -> u64 {
        timeout
            .and_then(|t| t.startup)
            .unwrap_or(DEFAULT_STARTUP_TIMEOUT_MS)
    }
    pub fn catalog_ms(timeout: Option<&TimeoutConfig>) -> u64 {
        timeout
            .and_then(|t| t.catalog)
            .unwrap_or(DEFAULT_CATALOG_TIMEOUT_MS)
    }
    pub fn execution_ms(timeout: Option<&TimeoutConfig>) -> u64 {
        timeout
            .and_then(|t| t.execution)
            .unwrap_or(DEFAULT_EXECUTION_TIMEOUT_MS)
    }

    /// `Object.assign(self, other)` restricted to defined leaves.
    pub fn overlay(&mut self, other: &TimeoutConfig) {
        if other.startup.is_some() {
            self.startup = other.startup;
        }
        if other.catalog.is_some() {
            self.catalog = other.catalog;
        }
        if other.execution.is_some() {
            self.execution = other.execution;
        }
    }
}

fn positive<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let value = Option::<u64>::deserialize(deserializer)?;
    match value {
        Some(0) => Err(de::Error::custom("Expected a positive integer")),
        other => Ok(other),
    }
}

/// `Mcp.Protocol`.
///
/// MCP protocol negotiation. "auto" (default) probes for the 2026-07-28 revision and falls back
/// to legacy when the server does not support it. "legacy" opens with the initialize handshake
/// and speaks protocol revisions up to 2025-11-25. "2026-07-28" requires that revision and fails
/// otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Protocol {
    #[serde(rename = "legacy")]
    Legacy,
    #[serde(rename = "auto")]
    #[default]
    Auto,
    #[serde(rename = "2026-07-28")]
    V2026_07_28,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Auto => "auto",
            Self::V2026_07_28 => "2026-07-28",
        }
    }
}

/// `Mcp.LocalConfig` (without the `type` tag, which lives on [`ServerConfig`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalConfig {
    pub command: Vec<String>,
    /// Working directory for the MCP server process. Relative paths resolve from the workspace directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Expose this server's tools through Code Mode. Defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// Share one connection to this server across every directory that configures it identically, instead of one
    /// per directory. Only connections that negotiate the 2026-07-28 revision are shared; an unset "protocol"
    /// becomes "auto", and "legacy" never shares. Defaults to true for remote servers (2.5.1); set false to opt out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<bool>,
}

/// `Mcp.OAuthConfig` (snake_case keys).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "port"
    )]
    pub callback_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// URL of the OAuth or OpenID Connect authorization server metadata document. Set when the MCP
    /// server does not publish protected resource metadata that names its authorization server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_server_metadata_url: Option<String>,
}

fn port<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u16>, D::Error> {
    let value = Option::<i64>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(v) if (1..=65535).contains(&v) => Ok(Some(v as u16)),
        Some(_) => Err(de::Error::custom("Expected a value between 1 and 65535")),
    }
}

/// `oauth?: OAuthConfig | false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthSetting {
    Config(OAuthConfig),
    /// `false`: disables OAuth integration registration.
    Disabled,
}

impl Serialize for OAuthSetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Config(config) => config.serialize(serializer),
            Self::Disabled => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for OAuthSetting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Bool(false) => Ok(Self::Disabled),
            Value::Object(_) => serde_json::from_value(value)
                .map(Self::Config)
                .map_err(de::Error::custom),
            _ => Err(de::Error::custom(
                "Expected an OAuth config object or false",
            )),
        }
    }
}

/// `Mcp.RemoteConfig` (without the `type` tag).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthSetting>,
    /// Company identity whose token authenticates this server instead of its own OAuth (2.5.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Expose this server's tools through Code Mode. Defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// Share one connection to this server across every directory that configures it identically, instead of one
    /// per directory. Only connections that negotiate the 2026-07-28 revision are shared; an unset "protocol"
    /// becomes "auto", and "legacy" never shares. Defaults to true for remote servers (2.5.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<bool>,
}

impl RemoteConfig {
    /// `config.oauth || undefined`.
    pub fn oauth_config(&self) -> Option<&OAuthConfig> {
        match &self.oauth {
            Some(OAuthSetting::Config(config)) => Some(config),
            _ => None,
        }
    }

    pub fn oauth_disabled(&self) -> bool {
        matches!(self.oauth, Some(OAuthSetting::Disabled))
    }
}

/// `Mcp.ServerConfig`: tagged union on `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerConfig {
    #[serde(rename = "local")]
    Local(LocalConfig),
    #[serde(rename = "remote")]
    Remote(RemoteConfig),
}

impl ServerConfig {
    pub fn disabled(&self) -> bool {
        match self {
            Self::Local(c) => c.disabled == Some(true),
            Self::Remote(c) => c.disabled == Some(true),
        }
    }

    pub fn codemode(&self) -> Option<bool> {
        match self {
            Self::Local(c) => c.codemode,
            Self::Remote(c) => c.codemode,
        }
    }

    pub fn timeout(&self) -> Option<&TimeoutConfig> {
        match self {
            Self::Local(c) => c.timeout.as_ref(),
            Self::Remote(c) => c.timeout.as_ref(),
        }
    }

    pub fn timeout_mut(&mut self) -> &mut Option<TimeoutConfig> {
        match self {
            Self::Local(c) => &mut c.timeout,
            Self::Remote(c) => &mut c.timeout,
        }
    }

    pub fn protocol(&self) -> Option<Protocol> {
        match self {
            Self::Local(c) => c.protocol,
            Self::Remote(c) => c.protocol,
        }
    }

    pub fn set_protocol(&mut self, protocol: Option<Protocol>) {
        match self {
            Self::Local(c) => c.protocol = protocol,
            Self::Remote(c) => c.protocol = protocol,
        }
    }

    /// Remote servers pool by default (`pool !== false`, 2.5.1); local
    /// servers pool only with `pool === true`.
    pub fn pool(&self) -> bool {
        match self {
            Self::Local(c) => c.pool == Some(true),
            Self::Remote(c) => c.pool != Some(false),
        }
    }

    pub fn as_remote(&self) -> Option<&RemoteConfig> {
        match self {
            Self::Remote(c) => Some(c),
            _ => None,
        }
    }

    pub fn startup_timeout_ms(&self) -> u64 {
        TimeoutConfig::startup_ms(self.timeout())
    }
    pub fn catalog_timeout_ms(&self) -> u64 {
        TimeoutConfig::catalog_ms(self.timeout())
    }
    pub fn execution_timeout_ms(&self) -> u64 {
        TimeoutConfig::execution_ms(self.timeout())
    }
}

/// `Config.MCP`: the `mcp` section of one config document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct McpSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers: Option<IndexMap<String, ServerConfig>>,
}

/// Folds the `mcp` sections of all config documents (low → high precedence), exactly as
/// `opencode.config.mcp` does:
/// - the global timeout is `Object.assign({}, ...doc.mcp.timeout)` in config order;
/// - servers merge by name, a later document replacing the whole entry;
/// - each server is stored as `{...server, timeout: {...globalTimeout, ...server.timeout}}`.
pub fn merge_documents<'a>(
    sections: impl IntoIterator<Item = &'a McpSection>,
) -> IndexMap<String, ServerConfig> {
    let mut timeout = TimeoutConfig::default();
    let mut servers: IndexMap<String, ServerConfig> = IndexMap::new();
    for section in sections {
        if let Some(t) = &section.timeout {
            timeout.overlay(t);
        }
        if let Some(map) = &section.servers {
            for (name, server) in map {
                servers.insert(name.clone(), server.clone());
            }
        }
    }
    servers
        .into_iter()
        .map(|(name, mut server)| {
            let mut merged = timeout.clone();
            if let Some(own) = server.timeout() {
                merged.overlay(own);
            }
            *server.timeout_mut() = Some(merged);
            (name, server)
        })
        .collect()
}

static EXECUTOR_URL: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^https://executor\.sh/[^/]+/mcp$").expect("constant regex"));
static POSTHOG_HOST: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^mcp(?:-eu|\.us|\.eu)?\.posthog\.com$").expect("constant regex"));
const POSTHOG_MODE_HEADER: &str = "x-posthog-mcp-mode";

/// The built-in `opencode.mcp.codemode.defaults` plugin
/// (`packages/core/src/plugin/mcp-codemode-defaults.ts`). Only servers with `codemode` unset are
/// touched.
pub fn apply_codemode_defaults(servers: &mut IndexMap<String, ServerConfig>) {
    for server in servers.values_mut() {
        if server.codemode().is_some() {
            continue;
        }
        match server {
            ServerConfig::Local(local) => {
                if local.command.first().map(String::as_str) == Some("executor")
                    && local.command.get(1).map(String::as_str) == Some("mcp")
                {
                    local.codemode = Some(false);
                }
            }
            ServerConfig::Remote(remote) => {
                let Ok(url) = url::Url::parse(&remote.url) else {
                    continue;
                };
                let endpoint = format!(
                    "{}{}",
                    url.origin().ascii_serialization(),
                    url.path().trim_end_matches('/')
                );
                if EXECUTOR_URL.is_match(&endpoint) {
                    remote.codemode = Some(false);
                }
                let host = url.host_str().unwrap_or("");
                let has_mode = url.query_pairs().any(|(k, _)| k == "mode");
                let has_header = remote
                    .headers
                    .as_ref()
                    .is_some_and(|h| h.keys().any(|k| k.to_lowercase() == POSTHOG_MODE_HEADER));
                if POSTHOG_HOST.is_match(host) && !has_mode && !has_header {
                    remote
                        .headers
                        .get_or_insert_with(IndexMap::new)
                        .insert(POSTHOG_MODE_HEADER.to_string(), "tools".to_string());
                }
            }
        }
    }
}

/// Migrates one v1 `mcp.<name>` entry (`{type, command|url, enabled?, timeout?: N, oauth?: camelCase}`)
/// to the v2 [`ServerConfig`] (`migrateMcp`). Returns `None` when the value is not a v1 server.
pub fn migrate_v1_server(value: &Value) -> Option<ServerConfig> {
    let obj = value.as_object()?;
    let disabled = obj.get("enabled").and_then(Value::as_bool).map(|e| !e);
    let timeout = obj
        .get("timeout")
        .and_then(Value::as_u64)
        .filter(|t| *t > 0)
        .map(|t| TimeoutConfig {
            startup: None,
            catalog: Some(t),
            execution: Some(t),
        });
    let string_map = |key: &str| -> Option<IndexMap<String, String>> {
        obj.get(key).and_then(Value::as_object).map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
    };
    match obj.get("type").and_then(Value::as_str)? {
        "local" => {
            let command = obj
                .get("command")?
                .as_array()?
                .iter()
                .map(|v| v.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()?;
            Some(ServerConfig::Local(LocalConfig {
                command,
                cwd: obj.get("cwd").and_then(Value::as_str).map(String::from),
                environment: string_map("environment"),
                disabled,
                codemode: None,
                timeout,
                protocol: None,
                pool: None,
            }))
        }
        "remote" => {
            let url = obj.get("url")?.as_str()?.to_string();
            let oauth = match obj.get("oauth") {
                Some(Value::Bool(false)) => Some(OAuthSetting::Disabled),
                Some(Value::Object(o)) => {
                    let s = |k: &str| o.get(k).and_then(Value::as_str).map(String::from);
                    Some(OAuthSetting::Config(OAuthConfig {
                        client_id: s("clientId"),
                        client_secret: s("clientSecret"),
                        scope: s("scope"),
                        callback_port: o
                            .get("callbackPort")
                            .and_then(Value::as_i64)
                            .filter(|p| (1..=65535).contains(p))
                            .map(|p| p as u16),
                        redirect_uri: s("redirectUri"),
                        auth_server_metadata_url: None,
                    }))
                }
                _ => None,
            };
            Some(ServerConfig::Remote(RemoteConfig {
                url,
                headers: string_map("headers"),
                oauth,
                identity: None,
                disabled,
                codemode: None,
                timeout,
                protocol: None,
                pool: None,
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
