//! Typed v2 location configuration schema (`packages/schema/src/config.ts` + `config/**`).
//!
//! Field order matches the original schema declaration order, so `serde_json::to_value`
//! produces the same canonical (encoded) JSON as `Schema.encode` in the original. Decoding is
//! implemented by [`Decode`] (Effect Schema semantics: excess properties ignored, optional keys
//! may be absent but not `null`, malformed values fail the containing value).

use std::path::PathBuf;

use indexmap::IndexMap;
use oc_schema::types::{Effect as PermissionEffect, PermissionRule};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::decode::{Decode, opt, record, req, req_with};

pub type Ruleset = Vec<PermissionRule>;
pub type JsonRecord = IndexMap<String, Value>;
pub type StringRecord = IndexMap<String, String>;

macro_rules! literal_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub const ALL: &'static [&'static str] = &[$($text),+];
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
        impl Decode for $name {
            fn decode(value: &Value) -> Option<Self> {
                Self::parse(value.as_str()?)
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

/// Implement serde `Deserialize` through [`Decode`] so consumers can use serde directly.
macro_rules! deserialize_via_decode {
    ($($name:ty),+ $(,)?) => {$(
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let value = Value::deserialize(d)?;
                <$name as Decode>::decode(&value)
                    .ok_or_else(|| serde::de::Error::custom(concat!("invalid ", stringify!($name))))
            }
        }
    )+};
}

literal_enum!(
    /// `update`: "Disable updates, notify when one is available, or install updates automatically"
    UpdatePolicy { Disable = "disable", Notify = "notify", Auto = "auto" }
);
literal_enum!(
    /// `share`
    Share { Manual = "manual", Auto = "auto", Disabled = "disabled" }
);
literal_enum!(AgentMode { Subagent = "subagent", Primary = "primary", All = "all" });
literal_enum!(McpProtocol { Legacy = "legacy", Auto = "auto", V20260728 = "2026-07-28" });
literal_enum!(Transport { Http = "http", Websocket = "websocket" });
literal_enum!(MaxTokensField { MaxCompletionTokens = "max_completion_tokens", MaxTokens = "max_tokens" });
literal_enum!(
    /// `Provider.Encoding`: HTTP request body compression; only endpoints known to decode it should enable it.
    Encoding { Zstd = "zstd", Gzip = "gzip", None = "none" }
);
literal_enum!(
    /// `Tool.FreeformFormat`: a freeform tool input format (`text`, `regex` or `lark`).
    FreeformFormat { Text = "text", Regex = "regex", Lark = "lark" }
);
literal_enum!(
    /// `Model.CacheFormat`: prompt-cache marker syntax the endpoint accepts.
    CacheFormat { Anthropic = "anthropic", Alibaba = "alibaba" }
);
literal_enum!(
    /// `ConfigPolicy.Action`: `provider.use` (a provider ID), `tool.use` (`<tool>:<input>`), `integration.connect`
    /// (an integration ID: which integrations are listed and connectable), `integration.use`
    /// (`<integration>#<account>`, or the bare integration ID for connectionless use), and `mcp.use`, `skill.use`,
    /// `plugin.use` (an MCP server name, skill ID or plugin target), and `websearch.use` (a web search provider ID,
    /// 2.2.7). `experimental.server.pair` (resource `*`, v2.4.6 #68919): `deny` turns off remote access to the server:
    /// pairing, paired devices, connections from other machines, and the remote access tunnel.
    PolicyAction {
        ProviderUse = "provider.use",
        ToolUse = "tool.use",
        ExperimentalServerPair = "experimental.server.pair",
        IntegrationConnect = "integration.connect",
        IntegrationUse = "integration.use",
        McpUse = "mcp.use",
        SkillUse = "skill.use",
        PluginUse = "plugin.use",
        WebsearchUse = "websearch.use",
    }
);
literal_enum!(PolicyEffect { Allow = "allow", Deny = "deny" });

mod agent;
mod experimental;
mod extensions;
mod identity;
mod lsp;
mod mcp;
mod options;
mod provider;
mod warming;

pub use agent::{AGENT_FIELDS, Agent, ModelSelection, Request, is_hex_color};
pub use experimental::{
    Experimental, IdleTimeout, ImageGenerate, MachineRelays, Policy, VideoGenerate,
};
pub use extensions::{
    Command, Compaction, CompactionBuffer, CompactionKeep, Plugin, PluginEntry, Reference,
    ReferenceGit, ReferenceLocal,
};
pub use identity::{IdentityInfo, IdentityToken};
pub use lsp::{Formatter, FormatterEntry, Lsp, LspEntry, LspServer};
pub use mcp::{
    MCP_TIMEOUT_FIELDS, Mcp, McpLocal, McpOAuth, McpOAuthSetting, McpRemote, McpServer, McpTimeout,
    port,
};
pub use options::{
    Enterprise, Media, MediaImage, ToolOutput, Watcher, WebSearch, Worktree, js_trim,
};
pub use provider::{
    Cache, CacheWarming, Capabilities, Compatibility, Cost, CostCache, CostSetting, CostTier,
    Limit, ModelSettings, Provider, ProviderCompaction, ProviderCompatibility, ProviderModel,
    Reasoning, ReasoningBudget, Settings, TimeoutSetting, Tls, Variant, VariantSettings,
};
pub use warming::{Duration, Warming, WarmingInfo, WarmingInterval};

// ---------------------------------------------------------------------------------------------
// Permission rules (`packages/schema/src/permission.ts`)
// ---------------------------------------------------------------------------------------------

pub fn decode_effect(value: &Value) -> Option<PermissionEffect> {
    match value.as_str()? {
        "allow" => Some(PermissionEffect::Allow),
        "deny" => Some(PermissionEffect::Deny),
        "ask" => Some(PermissionEffect::Ask),
        _ => None,
    }
}

impl Decode for PermissionRule {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(PermissionRule {
            action: req(o, "action")?,
            resource: req(o, "resource")?,
            effect: req_with(o, "effect", decode_effect)?,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Info
// ---------------------------------------------------------------------------------------------

/// `Config.Info` — one canonical location configuration document.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Info {
    /// JSON schema reference for configuration validation
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Default shell to use for terminal and shell tool execution
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Default model to use when no session or agent model is selected
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    /// Default primary agent to use when no session agent is selected
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdatePolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share: Option<Share>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enterprise: Option<Enterprise>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// IANA time zone for schedules, e.g. America/Los_Angeles. Defaults to the server's local zone
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Run prompts, shell commands or Code Mode actions on a timer, on a cron schedule, or on push events from
    /// connected MCP servers. Defaults to true; set false to disable (2.4.1; opencode-rs reads it through
    /// `oc_core::automation::settings_of`, which keeps automations off until set to true for now).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Ruleset>,
    /// Ordered policies controlling access to providers, tools, and integrations
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<Policy>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<IndexMap<String, Agent>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watcher: Option<Watcher>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatter: Option<Formatter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lsp: Option<Lsp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<Media>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<ToolOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Mcp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Compaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<IndexMap<String, Command>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<IndexMap<String, Reference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub websearch: Option<WebSearch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<Plugin>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warming: Option<Warming>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub providers: Option<IndexMap<String, Provider>>,
    /// Named company sign-ins providers and remote MCP servers reference by `identity` (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identities: Option<IndexMap<String, IdentityInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental: Option<Experimental>,
}

impl Decode for Info {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Info {
            schema: opt(o, "$schema")?,
            shell: opt(o, "shell")?,
            model: opt(o, "model")?,
            default_agent: opt(o, "default_agent")?,
            update: opt(o, "update")?,
            share: opt(o, "share")?,
            enterprise: opt(o, "enterprise")?,
            username: opt(o, "username")?,
            timezone: opt(o, "timezone")?,
            automations: opt(o, "automations")?,
            permissions: opt(o, "permissions")?,
            policies: opt(o, "policies")?,
            agents: opt(o, "agents")?,
            snapshots: opt(o, "snapshots")?,
            watcher: opt(o, "watcher")?,
            formatter: opt(o, "formatter")?,
            lsp: opt(o, "lsp")?,
            media: opt(o, "media")?,
            tool_output: opt(o, "tool_output")?,
            mcp: opt(o, "mcp")?,
            compaction: opt(o, "compaction")?,
            skills: opt(o, "skills")?,
            commands: opt(o, "commands")?,
            instructions: opt(o, "instructions")?,
            references: opt(o, "references")?,
            websearch: opt(o, "websearch")?,
            plugins: opt(o, "plugins")?,
            worktree: opt(o, "worktree")?,
            warming: opt(o, "warming")?,
            providers: opt(o, "providers")?,
            identities: opt(o, "identities")?,
            experimental: opt(o, "experimental")?,
        })
    }
}

impl Info {
    /// Decode a canonical document (`Schema.decodeUnknownOption(Info, …)`).
    pub fn from_value(value: &Value) -> Option<Info> {
        Info::decode(value)
    }
    /// Encode to canonical JSON (`Schema.encode(Info)`).
    pub fn to_value(&self) -> Value {
        crate::decode::encode(self)
    }
}

deserialize_via_decode!(
    Info,
    ModelSelection,
    Agent,
    Command,
    Provider,
    ProviderModel,
    McpServer,
    McpTimeout,
    Reference,
    Plugin,
    Policy,
    Warming,
    Duration,
    Formatter,
    Lsp,
    WebSearch,
    Compaction,
    Media,
    ToolOutput,
    Worktree,
    Experimental,
    IdleTimeout,
    Settings,
);

/// `Config.Patch`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub shell: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------------------------

/// The integration connection that delivered a config document (`ConfigIntegration.Document`), such as the
/// OpenCode Console's workspace config. Its providers authenticate with, and only exist for, that connection,
/// and its policies are those of the organization behind it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntegrationSource {
    #[serde(rename = "integrationID")]
    pub integration_id: String,
    /// `Connection.Info`: `{type: "credential", id, label, method}` or `{type: "env", name}`.
    pub connection: Value,
    /// Organization behind the connection, named in denials by the document's policies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    /// The account of the connection's stored credential (`ManagedPolicy.account`: `metadata.orgID`, else
    /// `metadata.accountID`), which `integration.use` names as `<integration>#<account>`. Not serialized.
    #[serde(skip)]
    pub account: Option<String>,
}

impl IntegrationSource {
    /// `IntegrationConnection.key(connection)`: `credential:<id>` or `env:<name>`.
    pub fn connection_key(&self) -> Option<String> {
        let c = self.connection.as_object()?;
        match c.get("type")?.as_str()? {
            "credential" => Some(format!("credential:{}", c.get("id")?.as_str()?)),
            "env" => Some(format!("env:{}", c.get("name")?.as_str()?)),
            _ => None,
        }
    }
}

/// `Config.Entry`: lowest priority first.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Entry {
    /// One parsed + normalized config document; `path` is absent for virtual sources.
    Document {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<PathBuf>,
        info: Box<Info>,
        /// Set on a document an integration connection contributes (`ConfigIntegration.Document`).
        #[serde(flatten)]
        integration: Option<IntegrationSource>,
        /// The well-known origin that delivered the document (`ConfigIntegration.WellKnownDocument`): its
        /// `integrationID`, which `integration.use` decides the providers it defines by.
        #[serde(rename = "integrationID", skip_serializing_if = "Option::is_none")]
        wellknown: Option<String>,
    },
    /// A config root directory scanned for Markdown agents/commands, plugins and skills.
    Directory { path: PathBuf },
}

impl Entry {
    pub fn document(path: Option<PathBuf>, info: Info) -> Entry {
        Entry::Document {
            path,
            info: Box::new(info),
            integration: None,
            wellknown: None,
        }
    }
    /// The origin of a well-known document.
    pub fn wellknown(&self) -> Option<&str> {
        match self {
            Entry::Document { wellknown, .. } => wellknown.as_deref(),
            Entry::Directory { .. } => None,
        }
    }
    /// The integration connection behind an integration document.
    pub fn integration(&self) -> Option<&IntegrationSource> {
        match self {
            Entry::Document { integration, .. } => integration.as_ref(),
            Entry::Directory { .. } => None,
        }
    }
    pub fn info(&self) -> Option<&Info> {
        match self {
            Entry::Document { info, .. } => Some(info),
            Entry::Directory { .. } => None,
        }
    }
    pub fn path(&self) -> Option<&PathBuf> {
        match self {
            Entry::Document { path, .. } => path.as_ref(),
            Entry::Directory { path } => Some(path),
        }
    }
    pub fn directory(&self) -> Option<&PathBuf> {
        match self {
            Entry::Directory { path } => Some(path),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let o = value
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("invalid Config.Entry"))?;
        match o.get("type").and_then(Value::as_str) {
            Some("document") => {
                let path = match o.get("path") {
                    None => None,
                    Some(Value::String(s)) => Some(PathBuf::from(s)),
                    Some(_) => {
                        return Err(serde::de::Error::custom("invalid Config.Document path"));
                    }
                };
                let info = o
                    .get("info")
                    .and_then(Info::decode)
                    .ok_or_else(|| serde::de::Error::custom("invalid Config.Info"))?;
                let integration = match (
                    o.get("integrationID").and_then(Value::as_str),
                    o.get("connection"),
                ) {
                    (Some(id), Some(connection)) => Some(IntegrationSource {
                        integration_id: id.to_string(),
                        connection: connection.clone(),
                        organization: o
                            .get("organization")
                            .and_then(Value::as_str)
                            .map(String::from),
                        account: None,
                    }),
                    _ => None,
                };
                let wellknown = match (
                    o.get("integrationID").and_then(Value::as_str),
                    o.get("connection"),
                ) {
                    (Some(id), None) => Some(id.to_string()),
                    _ => None,
                };
                Ok(Entry::Document {
                    path,
                    info: Box::new(info),
                    integration,
                    wellknown,
                })
            }
            Some("directory") => {
                let path = o
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::custom("invalid Config.Directory path"))?;
                Ok(Entry::Directory {
                    path: PathBuf::from(path),
                })
            }
            _ => Err(serde::de::Error::custom("invalid Config.Entry")),
        }
    }
}

/// `Config.Event.Updated` type string.
pub const EVENT_UPDATED: &str = "config.updated";
