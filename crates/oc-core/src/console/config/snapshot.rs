//! The published Console snapshot per location: instructions, skill references and the cached documents.

use super::{INTEGRATION_ID, WEBSEARCH_ID};
use indexmap::IndexMap;
use oc_ai::credentials::integration::ConnectionInfo;
use oc_config::schema::{Entry, Info};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;

/// One of the workspace's instructions.
#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
    pub id: String,
    pub content: String,
}

/// One of the workspace's skills, by version (its files download separately).
#[derive(Debug, Clone, PartialEq)]
pub struct SkillRef {
    pub slug: String,
    pub version: String,
}

/// What the plugin last loaded for a location.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The Console's config (`ConfigIntegration.Remote`), when it has one.
    pub remote: Option<Info>,
    /// The workspace's instructions (with a config only).
    pub instructions: Vec<Instruction>,
    /// The workspace's skills (with a config only).
    pub skills: Vec<SkillRef>,
    /// The active OpenCode Console connection.
    pub connection: Option<ConnectionInfo>,
    /// The organization behind the connection (`metadata.orgName`).
    pub organization: Option<String>,
    /// The account `integration.use` names (`ManagedPolicy.account` of the stored credential).
    pub account: Option<String>,
    /// The config says the workspace has event watches (`x-opencode-event-watches`, 2.2.7).
    pub watches: bool,
    /// The config says the member may share artifacts (`x-opencode-artifacts`, 2.3.1).
    pub artifacts: bool,
}

impl Snapshot {
    /// `owner`: the account and workspace downloaded skills belong to, so a switch hides them right away.
    pub fn owner(&self) -> String {
        format!(
            "{}:{}",
            self.connection
                .as_ref()
                .map(ConnectionInfo::key)
                .unwrap_or_default(),
            self.organization.clone().unwrap_or_default()
        )
    }

    /// Whether the workspace's instructions and skills apply at a location with config `entries`: the location
    /// holds the Console document unchanged. Managed `integration.use: deny` makes config layer a policies-only
    /// copy, which withholds instructions and skills too.
    pub fn allowed(&self, entries: &[Entry]) -> bool {
        self.document()
            .is_some_and(|document| entries.contains(&document))
    }

    /// The workspace's instructions as discovered instruction files.
    pub fn instruction_files(&self) -> Vec<crate::instructions::File> {
        self.instructions
            .iter()
            .map(|i| crate::instructions::File {
                path: format!("OpenCode Console instruction {}", i.id),
                content: i.content.clone(),
            })
            .collect()
    }
    /// The Console selected its hosted search and the location is signed in (`websearch.transform`).
    pub fn offers_websearch(&self) -> bool {
        self.connection.is_some()
            && matches!(
                self.remote.as_ref().and_then(|r| r.websearch.as_ref()),
                Some(oc_config::schema::WebSearch::Provider(id)) if id == WEBSEARCH_ID
            )
    }

    /// The integration document the snapshot contributes to config.
    pub fn document(&self) -> Option<Entry> {
        let (remote, connection) = (self.remote.clone()?, self.connection.as_ref()?);
        let mut document = oc_config::integration::make(
            INTEGRATION_ID,
            connection_json(connection),
            self.organization.clone(),
            remote,
        );
        if let Entry::Document {
            integration: Some(source),
            ..
        } = &mut document
        {
            source.account = self.account.clone();
        }
        Some(document)
    }
}

/// `Connection.Info` without its status.
fn connection_json(connection: &ConnectionInfo) -> Value {
    match connection {
        ConnectionInfo::Credential {
            id, label, method, ..
        } => json!({"type": "credential", "id": id, "label": label, "method": method}),
        ConnectionInfo::Env { name, .. } => json!({"type": "env", "name": name}),
    }
}

/// Integration documents by location key (`Config.integration`), read by every config load of the location.
static DOCUMENTS: once_cell::sync::Lazy<Mutex<HashMap<String, Entry>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

/// The last snapshot by location key.
static SNAPSHOTS: once_cell::sync::Lazy<Mutex<HashMap<String, Snapshot>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

/// The integration documents of location `key`, in load order.
pub fn documents(key: &str) -> Vec<Entry> {
    DOCUMENTS.lock().get(key).cloned().into_iter().collect()
}

/// The last loaded snapshot of location `key`.
pub fn snapshot(key: &str) -> Snapshot {
    SNAPSHOTS.lock().get(key).cloned().unwrap_or_default()
}

/// Store a snapshot and its document; true when the document changed (config must reload).
pub fn publish(key: &str, next: Snapshot) -> bool {
    let document = next.document();
    SNAPSHOTS.lock().insert(key.to_string(), next);
    let mut documents = DOCUMENTS.lock();
    if documents.get(key) == document.as_ref() {
        return false;
    }
    match document {
        Some(document) => documents.insert(key.to_string(), document),
        None => documents.remove(key),
    };
    true
}

/// Forget a closed location.
pub fn forget(key: &str) {
    DOCUMENTS.lock().remove(key);
    SNAPSHOTS.lock().remove(key);
    SKILLS.lock().remove(key);
}

/// The skills downloaded for a location, tagged with the [`Snapshot::owner`] they were downloaded for.
#[derive(Debug, Clone, Default)]
pub struct ConsoleSkills {
    pub owner: String,
    pub items: Vec<ConsoleSkill>,
}

/// A downloaded skill and its other files (relative path → content).
#[derive(Debug, Clone, PartialEq)]
pub struct ConsoleSkill {
    pub skill: oc_config::sources::Skill,
    pub files: IndexMap<String, String>,
}

static SKILLS: once_cell::sync::Lazy<Mutex<HashMap<String, ConsoleSkills>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

/// The Console skills of location `key` for its current snapshot (`skills.transform`).
pub fn skills(key: &str) -> Vec<ConsoleSkill> {
    let owner = snapshot(key).owner();
    SKILLS
        .lock()
        .get(key)
        .filter(|s| s.owner == owner)
        .map(|s| s.items.clone())
        .unwrap_or_default()
}

/// The files of Console skill `id` at location `key` (`Skill.files`), for `skill://` reads.
pub fn skill_files(key: &str, id: &str) -> Option<IndexMap<String, String>> {
    skills(key)
        .into_iter()
        .find(|s| s.skill.id == id)
        .map(|s| s.files)
        .filter(|f| !f.is_empty())
}

/// Replaces location `key`'s skills; true when they changed.
pub fn set_skills(key: &str, owner: String, items: Vec<ConsoleSkill>) -> bool {
    let mut skills = SKILLS.lock();
    let changed = skills
        .get(key)
        .is_none_or(|s| s.owner != owner || s.items != items);
    skills.insert(key.to_string(), ConsoleSkills { owner, items });
    changed
}

/// Hides location `key`'s skills (not allowed, or signed out).
pub fn clear_skills(key: &str) -> bool {
    SKILLS
        .lock()
        .remove(key)
        .is_some_and(|s| !s.items.is_empty())
}
