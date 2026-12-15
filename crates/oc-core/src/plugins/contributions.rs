//! Plugin-contributed records: agents, skills, references, MCP servers, policies, commands, providers, models,
//! integrations, and search providers.

use std::path::Path;

use serde_json::{Value, json};

use super::{Plugins, command_handle};
use crate::location::Location;
use crate::plugins::catalog::{
    skill_files_from_json, skill_files_json, skill_from_json, skill_json,
};

impl Plugins {
    /// Agents: built-in (`opencode.agent`, `opencode.plan`) → plugins → configuration and browser.
    pub async fn agents(&self, location: &Location, home: &Path) -> crate::agent::Agents {
        let mut builtin = crate::agent::Agents::builtin(home);
        // Built-in plugins removed by configuration (`-opencode.agent`, `-opencode.plan`).
        if !self.builtin_enabled(&location.key, "opencode.agent") {
            builtin.items.retain(|id, _| id == "plan");
        }
        if !self.builtin_enabled(&location.key, "opencode.plan") {
            builtin.items.shift_remove("plan");
        }
        let builtin = if self.host.get().is_some() {
            let value = json!({
                "agents": builtin.items.values().collect::<Vec<_>>(),
                "default": builtin.default,
            });
            let out = self.transform(&location.key, "agent", value).await;
            let mut agents = crate::agent::Agents::default();
            for item in out
                .get("agents")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                match serde_json::from_value::<crate::agent::Agent>(item.clone()) {
                    Ok(agent) => {
                        agents.items.insert(agent.id.clone(), agent);
                    }
                    Err(error) => tracing::warn!(%error, agent = %item, "invalid plugin agent"),
                }
            }
            agents.default = out.get("default").and_then(Value::as_str).map(String::from);
            agents
        } else {
            builtin
        };
        let browser = self.builtin_enabled(&location.key, "opencode.browser");
        if !self.builtin_enabled(&location.key, "opencode.config.agent") {
            let mut out = builtin;
            if browser {
                for agent in out.items.values_mut() {
                    agent.permissions.extend(crate::location::browser_denies());
                }
            }
            return out;
        }
        location.agents_from(builtin, home, browser)
    }

    /// Skills: built-ins (`opencode.skill`) → plugins → compatibility roots and configuration.
    pub async fn skills(
        &self,
        location: &Location,
        global: &oc_util::Global,
        version: &str,
    ) -> Vec<oc_config::sources::Skill> {
        let captured = self
            .locations
            .lock()
            .get(&location.key)
            .and_then(|s| s.report_plugins.clone());
        let mut builtin = crate::skills::builtin_with(
            version,
            &captured.unwrap_or_else(|| crate::skills::configured_plugins(location)),
            &global.log,
        );
        if !self.builtin_enabled(&location.key, "opencode.skill") {
            builtin.clear();
        }
        // The OpenCode Console plugin (a provider plugin, after `opencode.skill`) adds the workspace's skills.
        if self.builtin_enabled(&location.key, crate::console::config::PLUGIN_ID) {
            for item in crate::console::config::skills(&location.key) {
                let mut skill = item.skill;
                skill.files = item
                    .files
                    .into_iter()
                    .filter(|(path, _)| path != "SKILL.md")
                    .collect();
                crate::skills::add(&mut builtin, skill);
            }
        }
        let builtin = if self.host.get().is_some() {
            // The files travel with the snapshot: a plugin's `add` (which takes no files) or `remove` drops a skill's
            // files, `update` keeps them (`Skill` editor).
            let value = json!({ "skills": builtin.iter().map(skill_json).collect::<Vec<_>>(), "files": skill_files_json(&builtin) });
            let out = self.transform(&location.key, "skill", value).await;
            let mut files = skill_files_from_json(out.get("files"));
            out.get("skills")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(skill_from_json)
                .map(|mut skill| {
                    skill.files = files.remove(&skill.id).unwrap_or_default();
                    skill
                })
                .collect()
        } else {
            builtin
        };
        // `opencode.tool.codemode-agents` is a pre plugin: it registers its skill only when the feature is enabled.
        let mut builtin = builtin;
        if oc_config::flag::enabled(&location.entries, "codemode_agents")
            && self.builtin_enabled(&location.key, "opencode.tool.codemode-agents")
        {
            crate::skills::add(&mut builtin, crate::skills::codemode_agents());
        }
        // `opencode.browser` (a `post` plugin before the compatibility and skill config plugins) adds its skill.
        if self.builtin_enabled(&location.key, "opencode.browser") {
            crate::skills::add(&mut builtin, crate::skills::browser());
        }
        let compat = self.builtin_enabled(&location.key, "opencode.config.compatibility");
        let config = self.builtin_enabled(&location.key, "opencode.config.skill");
        let mut skills =
            crate::skills::with_sources(builtin, location, global, compat, config).await;
        let policies = self.policies(location);
        skills.retain(|skill| crate::policy::skill_allowed(&policies, &skill.id));
        skills
    }

    /// References: pre plugins (including home memory) → external plugins → configuration
    /// (`opencode.config.reference` is a `post` plugin and therefore wins name conflicts).
    pub async fn references(
        &self,
        location: &Location,
        global: &oc_util::Global,
    ) -> Vec<crate::reference::Info> {
        let configured = if self.builtin_enabled(&location.key, "opencode.config.reference") {
            crate::reference::list(location, global)
        } else {
            vec![]
        };
        let memory = self
            .builtin_enabled(&location.key, crate::home_memory::PLUGIN_ID)
            .then(|| crate::home_memory::reference(location, global))
            .flatten();
        let overlay_configured = |mut out: Vec<crate::reference::Info>| {
            for info in configured.clone() {
                match out.iter_mut().find(|i| i.name == info.name) {
                    Some(existing) => *existing = info,
                    None => out.push(info),
                }
            }
            out
        };
        if self.host.get().is_none() {
            return overlay_configured(memory.into_iter().collect());
        }
        let seed: Vec<Value> = memory
            .iter()
            .map(|info| json!([info.name, info.source]))
            .collect();
        let out = self
            .transform(&location.key, "reference", json!({ "sources": seed }))
            .await;
        let mut sources: indexmap::IndexMap<String, oc_config::fold::ReferenceSource> =
            indexmap::IndexMap::new();
        for item in out
            .get("sources")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (Some(name), Some(source)) = (item.get(0).and_then(Value::as_str), item.get(1))
            else {
                continue;
            };
            match serde_json::from_value::<oc_config::fold::ReferenceSource>(source.clone()) {
                Ok(source) => {
                    sources.insert(name.to_string(), source);
                }
                Err(error) => tracing::warn!(%error, "invalid plugin reference source"),
            }
        }
        overlay_configured(crate::reference::infos(
            sources.into_iter().collect(),
            global,
        ))
    }

    /// MCP servers: configuration (`opencode.config.mcp`, a `pre` plugin) → plugins.
    pub async fn mcp_servers(
        &self,
        location: &Location,
        servers: indexmap::IndexMap<String, oc_mcp::config::ServerConfig>,
    ) -> indexmap::IndexMap<String, oc_mcp::config::ServerConfig> {
        let servers = if self.builtin_enabled(&location.key, "opencode.config.mcp") {
            servers
        } else {
            indexmap::IndexMap::new()
        };
        let policies = self.policies(location);
        let allowed = |servers: indexmap::IndexMap<String, oc_mcp::config::ServerConfig>| {
            servers
                .into_iter()
                .filter(|(name, _)| crate::policy::mcp_allowed(&policies, name))
                .collect()
        };
        if self.host.get().is_none() {
            return allowed(servers);
        }
        let value = json!({
            "servers": servers.iter().map(|(name, config)| json!([name, config])).collect::<Vec<_>>(),
            "removed": [],
        });
        let out = self.transform(&location.key, "mcp", value).await;
        let mut result = indexmap::IndexMap::new();
        for item in out
            .get("servers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (Some(name), Some(config)) = (item.get(0).and_then(Value::as_str), item.get(1))
            else {
                continue;
            };
            match serde_json::from_value::<oc_mcp::config::ServerConfig>(config.clone()) {
                Ok(config) => {
                    result.insert(name.to_string(), config);
                }
                Err(error) => tracing::warn!(%error, server = name, "invalid plugin MCP server"),
            }
        }
        allowed(result)
    }

    /// `opencode.config.policy` statements of a location (none when the plugin is disabled).
    pub fn policies(&self, location: &Location) -> Vec<oc_config::policy::Statement> {
        if !self.builtin_enabled(&location.key, crate::policy::PLUGIN_ID) {
            return vec![];
        }
        crate::policy::statements(&location.entries)
    }

    /// [`Plugins::policies`] for the location last loaded under `key`.
    pub fn policies_at(&self, key: &str) -> Vec<oc_config::policy::Statement> {
        let location = self
            .locations
            .lock()
            .get(key)
            .and_then(|s| s.location.clone());
        location.map(|l| self.policies(&l)).unwrap_or_default()
    }

    /// Commands: the native `pre` value (`{commands: [{name, description?, execute}]}`) → plugins.
    /// Returns the transformed list of (name, description, handle).
    pub async fn commands(
        &self,
        key: &str,
        native: Vec<(String, Option<String>)>,
    ) -> Vec<(String, Option<String>, String)> {
        let value = json!({
            "commands": native
                .iter()
                .map(|(name, description)| {
                    let mut v = json!({ "name": name });
                    if let Some(d) = description {
                        v["description"] = json!(d);
                    }
                    v["execute"] = json!({ "$fn": command_handle(name) });
                    v
                })
                .collect::<Vec<_>>(),
        });
        let out = self.transform(key, "command", value).await;
        out.get("commands")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|item| {
                let name = item.get("name")?.as_str()?.to_string();
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(String::from);
                let handle = oc_plugin::protocol::function_handle(item.get("execute")?)
                    .map(String::from)
                    .unwrap_or_default();
                Some((name, description, handle))
            })
            .collect()
    }
}

mod providers;
