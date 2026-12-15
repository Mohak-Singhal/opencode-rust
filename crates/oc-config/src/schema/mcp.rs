//! MCP server configuration (`packages/schema/src/mcp.ts`): local/remote servers, OAuth and timeouts.

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::decode::{Decode, int, opt, opt_with, positive_int, record, req};

use super::{McpProtocol, StringRecord};

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct McpTimeout {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<u64>,
}

pub const MCP_TIMEOUT_FIELDS: &[&str] = &["startup", "catalog", "execution"];

impl Decode for McpTimeout {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(McpTimeout {
            startup: opt_with(o, "startup", positive_int)?,
            catalog: opt_with(o, "catalog", positive_int)?,
            execution: opt_with(o, "execution", positive_int)?,
        })
    }
}

impl McpTimeout {
    /// `Object.assign(self, other)` for defined leaves.
    pub fn assign(&mut self, other: &McpTimeout) {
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

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct McpOAuth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_server_metadata_url: Option<String>,
}

pub fn port(value: &Value) -> Option<u16> {
    let i = int(value)?;
    (1..=65535).contains(&i).then_some(i as u16)
}

impl Decode for McpOAuth {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(McpOAuth {
            client_id: opt(o, "client_id")?,
            client_secret: opt(o, "client_secret")?,
            scope: opt(o, "scope")?,
            callback_port: opt_with(o, "callback_port", port)?,
            redirect_uri: opt(o, "redirect_uri")?,
            auth_server_metadata_url: opt(o, "auth_server_metadata_url")?,
        })
    }
}

/// `OAuthConfig | false`
#[derive(Debug, Clone, PartialEq)]
pub enum McpOAuthSetting {
    Disabled,
    Config(McpOAuth),
}

impl Serialize for McpOAuthSetting {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            McpOAuthSetting::Disabled => s.serialize_bool(false),
            McpOAuthSetting::Config(c) => c.serialize(s),
        }
    }
}

impl Decode for McpOAuthSetting {
    fn decode(value: &Value) -> Option<Self> {
        if value == &Value::Bool(false) {
            return Some(McpOAuthSetting::Disabled);
        }
        McpOAuth::decode(value).map(McpOAuthSetting::Config)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpLocal {
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<McpTimeout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<McpProtocol>,
    /// Share one connection between locations with the same server settings (2.2.7 opt-in; accepted, opencode-rs connects
    /// per location).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpRemote {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthSetting>,
    /// Company identity whose token authenticates this server instead of its own OAuth (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<McpTimeout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<McpProtocol>,
    /// Share one connection between locations with the same server settings (2.2.7 opt-in; accepted, opencode-rs connects
    /// per location).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<bool>,
}

/// `Mcp.ServerConfig`, discriminated by `type`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpServer {
    Local(McpLocal),
    Remote(McpRemote),
}

impl McpServer {
    pub fn timeout(&self) -> Option<&McpTimeout> {
        match self {
            McpServer::Local(l) => l.timeout.as_ref(),
            McpServer::Remote(r) => r.timeout.as_ref(),
        }
    }
    pub fn set_timeout(&mut self, timeout: Option<McpTimeout>) {
        match self {
            McpServer::Local(l) => l.timeout = timeout,
            McpServer::Remote(r) => r.timeout = timeout,
        }
    }
    pub fn disabled(&self) -> Option<bool> {
        match self {
            McpServer::Local(l) => l.disabled,
            McpServer::Remote(r) => r.disabled,
        }
    }
}

impl Decode for McpServer {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        match o.get("type")?.as_str()? {
            "local" => Some(McpServer::Local(McpLocal {
                command: req(o, "command")?,
                cwd: opt(o, "cwd")?,
                environment: opt(o, "environment")?,
                disabled: opt(o, "disabled")?,
                codemode: opt(o, "codemode")?,
                timeout: opt(o, "timeout")?,
                protocol: opt(o, "protocol")?,
                pool: opt(o, "pool")?,
            })),
            "remote" => Some(McpServer::Remote(McpRemote {
                url: req(o, "url")?,
                headers: opt(o, "headers")?,
                oauth: opt(o, "oauth")?,
                identity: opt(o, "identity")?,
                disabled: opt(o, "disabled")?,
                codemode: opt(o, "codemode")?,
                timeout: opt(o, "timeout")?,
                protocol: opt(o, "protocol")?,
                pool: opt(o, "pool")?,
            })),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Mcp {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<McpTimeout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub servers: Option<IndexMap<String, McpServer>>,
}

impl Decode for Mcp {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Mcp {
            timeout: opt(o, "timeout")?,
            servers: opt(o, "servers")?,
        })
    }
}
