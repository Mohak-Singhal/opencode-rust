//! The agent fold.

use std::path::Path;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::schema::{Agent, AgentMode, Entry, ModelSelection, Ruleset};

use super::{default_agent, documents, expand_permissions, permissions};

/// Mutable agent state edited by the agent fold (mirrors core's `Agent.Info` fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AgentState {
    pub model: Option<ModelSelection>,
    pub headers: IndexMap<String, String>,
    pub body: IndexMap<String, Value>,
    pub system: Option<String>,
    /// Runtime/plugin-only Agent.Info.instructions; ConfigAgent.Info cannot set this in pinned 2.4.2.
    pub instructions: Option<Value>,
    pub description: Option<String>,
    pub mode: Option<AgentMode>,
    pub hidden: Option<bool>,
    pub color: Option<String>,
    pub steps: Option<u64>,
    pub permissions: Ruleset,
}

impl AgentState {
    /// Overlay one configured agent item (fields replace; request headers/body `Object.assign`;
    /// permissions appended after expansion).
    pub fn apply(&mut self, item: &Agent, home: &Path) {
        if let Some(m) = &item.model {
            self.model = Some(m.clone());
        }
        if let Some(r) = &item.request {
            self.headers.extend(r.headers.clone().unwrap_or_default());
            self.body.extend(r.body.clone().unwrap_or_default());
        }
        if item.system.is_some() {
            self.system = item.system.clone();
        }
        if item.description.is_some() {
            self.description = item.description.clone();
        }
        if item.mode.is_some() {
            self.mode = item.mode;
        }
        if item.hidden.is_some() {
            self.hidden = item.hidden;
        }
        if item.color.is_some() {
            self.color = item.color.clone();
        }
        if item.steps.is_some() {
            self.steps = item.steps;
        }
        if let Some(p) = &item.permissions {
            self.permissions.extend(expand_permissions(p, home));
        }
    }
}

/// Result of the agent fold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentFold {
    pub default_agent: Option<String>,
    pub agents: IndexMap<String, AgentState>,
}

/// The agent plugin transform: `existing` are agents registered before config (built-ins).
/// Every existing agent gets the top-level permissions appended; then each document's agents are
/// applied in order (`disabled: true` removes; new agents start with the top-level permissions).
/// Pass [`crate::sources::agent_documents`] to include Markdown agents.
pub fn agents(
    documents_: &[Entry],
    home: &Path,
    existing: IndexMap<String, AgentState>,
) -> AgentFold {
    let global = permissions(documents_, home);
    let mut agents = existing;
    for agent in agents.values_mut() {
        agent.permissions.extend(global.iter().cloned());
    }
    for (_, info) in documents(documents_) {
        for (id, item) in info.agents.iter().flatten() {
            if item.disabled == Some(true) {
                agents.shift_remove(id);
                continue;
            }
            let agent = agents.entry(id.clone()).or_insert_with(|| AgentState {
                permissions: global.clone(),
                ..Default::default()
            });
            agent.apply(item, home);
        }
    }
    AgentFold {
        default_agent: default_agent(documents_).map(str::to_string),
        agents,
    }
}
