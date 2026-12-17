//! Experimental settings and managed policies.

use serde::Serialize;
use serde_json::Value;

use crate::decode::{Decode, non_negative_int, opt, opt_with, record, req};

use super::agent::ModelSelection;
use super::warming::Duration;
use super::{PolicyAction, PolicyEffect};

/// `ConfigPolicy.Info`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub action: PolicyAction,
    pub resource: String,
    pub effect: PolicyEffect,
}

impl Decode for Policy {
    /// `ConfigPolicy.Info`. Before `mcp.use`, `skill.use` and `plugin.use` existed, `integration.use` covered them
    /// with a resource prefix: every policy source decodes through here, so an `integration.use` statement whose
    /// resource is `mcp:…`, `skill:…` or `plugin:…` becomes the new action with the prefix stripped. A bare
    /// `integration.use` keeps its action.
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        let mut policy = Policy {
            action: req(o, "action")?,
            resource: req(o, "resource")?,
            effect: req(o, "effect")?,
        };
        if policy.action == PolicyAction::IntegrationUse
            && let Some((prefix, rest)) = policy.resource.split_once(':')
        {
            let action = match prefix {
                "mcp" => Some(PolicyAction::McpUse),
                "skill" => Some(PolicyAction::SkillUse),
                "plugin" => Some(PolicyAction::PluginUse),
                _ => None,
            };
            if let Some(action) = action {
                policy = Policy {
                    action,
                    resource: rest.to_string(),
                    effect: policy.effect,
                };
            }
        }
        Some(policy)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Experimental {
    /// Deprecated: the built-in shell permission scanner is now always enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portable_shell_scanner: Option<bool>,
    /// Deprecated: ignored because Code Mode always runs on the VM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode_vm: Option<bool>,
    /// Enable all flags except opt-in-only flags on any build channel, like OPENCODE_FLAGS=all (see [`crate::flag`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_flags: Option<bool>,
    /// Opt-in-only flag: the experimental todowrite tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub todo: Option<bool>,
    /// Flag: store new session media once in a deduplicated blob table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_blob: Option<bool>,
    /// Flag: experimental artifacts backed by pluggable providers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<bool>,
    /// Flag: OpenCode Console watches (`oc_core::console_watches`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub console_watches: Option<bool>,
    /// Flag: models.dev's recommended API per model (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_api: Option<bool>,
    /// Flag: service tiers as model speeds (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_speeds: Option<bool>,
    /// Flag: the full Code Mode work in progress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_codemode: Option<bool>,
    /// Flag: Code Mode REPL persistence across execute calls (2.5.1: on by
    /// default in local/dev builds; still requires `full_codemode`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode_repl: Option<bool>,
    /// Flag: Code Mode `agent()` and `llm()` APIs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode_agents: Option<bool>,
    /// Flag: machine-qualified tool paths (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machines: Option<bool>,
    /// Iroh relay servers for machine links: `false` or `[]` disables relays, omitted uses public relays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_relays: Option<MachineRelays>,
    /// Flag: the home folder's memory workspace (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_memory: Option<bool>,
    /// Flag: the per-project personal config dir (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_overlay: Option<bool>,
    /// Opt-in-only, local-only flag: `opencode:///api/...` from Code Mode (2.4.1; never on in an opencode-rs build).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opencode_api: Option<bool>,
    /// Flag: discover skills advertised by MCP servers (2.4.2; discovery is separately tracked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_skills: Option<bool>,
    /// Flag: persist active jobs and subagent lists in compaction checkpoints (2.4.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction_jobs: Option<bool>,
    /// Flag: the SQLite full-text index of sessions (2.4.1; accepted, not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlite_fts: Option<bool>,
    /// Flag: tunnel browser TCP traffic over an authenticated binary WebSocket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_stream_tunnel: Option<bool>,
    /// Flag: show MCP Apps (io.modelcontextprotocol/ui) in the desktop app (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_apps: Option<bool>,
    /// Flag: write-only environment secrets (2.5.1; opt-in only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_secrets: Option<bool>,
    /// Flag: LiteLLM provider with SSO sign-in and model discovery (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub litellm: Option<bool>,
    /// Flag: company identities for providers and remote MCP servers (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identities: Option<bool>,
    /// Flag: rich media in the TUI (2.5.1 registry entry).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rich_media: Option<bool>,
    /// Flag: model promotions from models.dev in the model picker (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_promotions: Option<bool>,
    /// Settings for the generate_video tool: `false` turns the tool off, `{model}` sets its preferred model
    /// (accepted; video generation is not ported yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_generate: Option<VideoGenerate>,
    /// Write each assistant part as its own session_part row instead of rewriting the whole message on every event.
    /// Defaults to true; `false` falls back to whole-message writes (read where an event projects: the session's
    /// location).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_rows: Option<bool>,
    /// Settings for the image generation tool: `false` turns the tool off, `{model}` sets its preferred model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_generate: Option<ImageGenerate>,
    /// Flag: list session media assets at GET /api/experimental/session/:sessionID/asset (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_asset: Option<bool>,
    /// Flag: offer the wait tool for background jobs (2.6.0; opt-in only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode_wait: Option<bool>,
    /// Flag: let subagent work join before it reports (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_join: Option<bool>,
    /// Flag: give Code Mode shell tool a timeout (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode_shell_timeout: Option<bool>,
    /// Flag: prepare summary for idle sessions >= 200k input tokens (2.6.0; opt-in only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_compaction: Option<bool>,
    /// Flag: offer Portkey in /connect and load models from its catalog (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portkey: Option<bool>,
    /// Flag: offer Bifrost in /connect and load models from its gateway (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bifrost: Option<bool>,
    /// Flag: report OIDC-identity providers as needing sign-in when signed out (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_status: Option<bool>,
    /// Flag: start desktop sessions without choosing a project (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_project: Option<bool>,
    /// Flag: multi-select sessions or tabs in desktop/web sidebar (2.6.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_multi_select: Option<bool>,
    /// Maximum subagent nesting depth. Defaults to 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_depth: Option<u64>,
    /// How long a location can go without session activity before its services are unloaded
    /// (accepted; opencode-rs never unloads idle locations).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location_idle_timeout: Option<IdleTimeout>,
    /// Deprecated: use top-level policies. Ordered policies controlling access to configured resources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<Policy>>,
}

impl Experimental {
    /// The value of a flag of the registry, or of a staged flag (`experimental.<key>`).
    pub fn flag(&self, key: &str) -> Option<bool> {
        match key {
            "todo" => self.todo,
            "media_blob" => self.media_blob,
            "artifacts" => self.artifacts,
            "console_watches" => self.console_watches,
            "recommended_api" => self.recommended_api,
            "model_speeds" => self.model_speeds,
            "full_codemode" => self.full_codemode,
            "codemode_agents" => self.codemode_agents,
            "machines" => self.machines,
            "home_memory" => self.home_memory,
            "project_overlay" => self.project_overlay,
            "opencode_api" => self.opencode_api,
            "mcp_skills" => self.mcp_skills,
            "compaction_jobs" => self.compaction_jobs,
            "sqlite_fts" => self.sqlite_fts,
            "browser_stream_tunnel" => self.browser_stream_tunnel,
            "mcp_apps" => self.mcp_apps,
            "env_secrets" => self.env_secrets,
            "litellm" => self.litellm,
            "identities" => self.identities,
            "rich_media" => self.rich_media,
            "model_promotions" => self.model_promotions,
            "codemode_repl" => self.codemode_repl,
            "session_asset" => self.session_asset,
            "codemode_wait" => self.codemode_wait,
            "subagent_join" => self.subagent_join,
            "codemode_shell_timeout" => self.codemode_shell_timeout,
            "idle_compaction" => self.idle_compaction,
            "portkey" => self.portkey,
            "bifrost" => self.bifrost,
            "identity_status" => self.identity_status,
            "no_project" => self.no_project,
            "sidebar_multi_select" => self.sidebar_multi_select,
            _ => None,
        }
    }
}

impl Decode for Experimental {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Experimental {
            portable_shell_scanner: opt(o, "portable_shell_scanner")?,
            codemode_vm: opt(o, "codemode_vm")?,
            all_flags: opt(o, "all_flags")?,
            todo: opt(o, "todo")?,
            media_blob: opt(o, "media_blob")?,
            artifacts: opt(o, "artifacts")?,
            console_watches: opt(o, "console_watches")?,
            recommended_api: opt(o, "recommended_api")?,
            model_speeds: opt(o, "model_speeds")?,
            full_codemode: opt(o, "full_codemode")?,
            codemode_repl: opt(o, "codemode_repl")?,
            codemode_agents: opt(o, "codemode_agents")?,
            machines: opt(o, "machines")?,
            machine_relays: opt(o, "machine_relays")?,
            home_memory: opt(o, "home_memory")?,
            project_overlay: opt(o, "project_overlay")?,
            opencode_api: opt(o, "opencode_api")?,
            mcp_skills: opt(o, "mcp_skills")?,
            compaction_jobs: opt(o, "compaction_jobs")?,
            sqlite_fts: opt(o, "sqlite_fts")?,
            browser_stream_tunnel: opt(o, "browser_stream_tunnel")?,
            mcp_apps: opt(o, "mcp_apps")?,
            env_secrets: opt(o, "env_secrets")?,
            litellm: opt(o, "litellm")?,
            identities: opt(o, "identities")?,
            rich_media: opt(o, "rich_media")?,
            model_promotions: opt(o, "model_promotions")?,
            video_generate: opt(o, "video_generate")?,
            part_rows: opt(o, "part_rows")?,
            image_generate: opt(o, "image_generate")?,
            session_asset: opt(o, "session_asset")?,
            codemode_wait: opt(o, "codemode_wait")?,
            subagent_join: opt(o, "subagent_join")?,
            codemode_shell_timeout: opt(o, "codemode_shell_timeout")?,
            idle_compaction: opt(o, "idle_compaction")?,
            portkey: opt(o, "portkey")?,
            bifrost: opt(o, "bifrost")?,
            identity_status: opt(o, "identity_status")?,
            no_project: opt(o, "no_project")?,
            sidebar_multi_select: opt(o, "sidebar_multi_select")?,
            subagent_depth: opt_with(o, "subagent_depth", non_negative_int)?,
            location_idle_timeout: opt(o, "location_idle_timeout")?,
            policies: opt(o, "policies")?,
        })
    }
}

#[cfg(test)]
mod machine_relay_tests {
    use super::*;

    #[test]
    fn machine_relays_decode_and_serialize_in_both_supported_forms() {
        let disabled =
            Experimental::decode(&serde_json::json!({ "machine_relays": false })).unwrap();
        assert_eq!(
            disabled.machine_relays,
            Some(MachineRelays::Disabled(false))
        );
        assert_eq!(
            serde_json::to_value(disabled).unwrap()["machine_relays"],
            serde_json::json!(false)
        );

        let custom = Experimental::decode(&serde_json::json!({
            "machine_relays": ["https://relay.example"]
        }))
        .unwrap();
        assert_eq!(
            custom.machine_relays,
            Some(MachineRelays::Custom(vec!["https://relay.example".into()]))
        );
        assert_eq!(
            serde_json::to_value(custom).unwrap()["machine_relays"],
            serde_json::json!(["https://relay.example"])
        );
        assert!(Experimental::decode(&serde_json::json!({ "machine_relays": true })).is_none());
        assert!(
            Experimental::decode(&serde_json::json!({
                "machine_relays": ["ftp://relay.example"]
            }))
            .is_none()
        );
    }
}

/// `experimental.machine_relays`: `false` disables relays; a string array selects custom relay URLs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MachineRelays {
    Disabled(bool),
    Custom(Vec<String>),
}

impl Decode for MachineRelays {
    fn decode(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(false) => Some(Self::Disabled(false)),
            Value::Array(_) => {
                let urls = Vec::<String>::decode(value)?;
                urls.iter()
                    .all(|raw| valid_machine_relay_url(raw))
                    .then_some(Self::Custom(urls))
            }
            _ => None,
        }
    }
}

fn valid_machine_relay_url(raw: &str) -> bool {
    if raw.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

/// `experimental.image_generate`: `boolean | {model?: Config.ModelSelection}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ImageGenerate {
    Enabled(bool),
    Settings {
        /// Default model for the tool when the agent doesn't choose one, as providerID/modelID.
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<ModelSelection>,
    },
}

impl Decode for ImageGenerate {
    fn decode(value: &Value) -> Option<Self> {
        if let Value::Bool(b) = value {
            return Some(ImageGenerate::Enabled(*b));
        }
        let o = record(value)?;
        Some(ImageGenerate::Settings {
            model: opt(o, "model")?,
        })
    }
}

/// `experimental.video_generate` (2.4.1): `boolean | {model?: Config.ModelSelection}`, the same shape as
/// `image_generate`.
pub type VideoGenerate = ImageGenerate;

/// `Schema.Union([Schema.DurationFromString, Schema.Literal(false)])`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum IdleTimeout {
    Never(bool),
    After(Duration),
}

impl Decode for IdleTimeout {
    fn decode(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(false) => Some(IdleTimeout::Never(false)),
            _ => Duration::decode(value).map(IdleTimeout::After),
        }
    }
}
