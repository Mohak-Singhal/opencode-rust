//! Client data store: projects server events into session/message/permission/form state and
//! caches per-location catalogs (`client/src/solid/data.ts`). Pure: follow-up reads are returned
//! as [`Effect`]s for the app to execute.

use crate::api::types::*;
use serde_json::{Value, json};

mod event_kinds;
mod events;
mod jobs;
mod messages;
mod run_events;
mod session_events;

/// Decode a wire payload without cloning its intermediate JSON tree.
pub(crate) fn decode_event<T: serde::de::DeserializeOwned>(
    value: &Value,
) -> Result<T, serde_json::Error> {
    serde::Deserialize::deserialize(value)
}
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Catalog {
    Agents,
    Commands,
    Models,
    Providers,
    References,
    Skills,
    Mcp,
    Integrations,
    Vcs,
    Shells,
    /// `GET /api/experimental/usage/limits` (`data.location.usage`): loaded only where something reads it.
    UsageLimits,
}

/// Follow-up reads requested by event handling.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    SessionSync(String),
    MessagesSync(String),
    PendingSync(String),
    ActiveSync,
    LocationSync,
    Catalog(String, Catalog),
    MessageGet(String, String),
    /// `data.job.sync(rootID)`: list the running jobs of a session tree (started by [`Store::job_sync_start`]).
    JobSync(String),
}

#[derive(Clone, Debug, Default)]
pub struct LocationData {
    pub info: Option<LocationInfo>,
    pub vcs: Option<Value>,
    pub agents: Option<Vec<AgentInfo>>,
    pub commands: Option<Vec<CommandInfo>>,
    pub models: Option<Vec<ModelInfo>>,
    pub providers: Option<Vec<ProviderInfo>>,
    pub references: Option<Vec<ReferenceInfo>>,
    pub skills: Option<Vec<SkillInfo>>,
    pub mcp: Option<Vec<McpServer>>,
    pub integrations: Option<Vec<Value>>,
    pub shells: Vec<ShellInfo>,
    /// The Go allowance and Console budgets of the OpenCode Console workspace the location is signed in
    /// to: `None` until loaded, `Some(None)` when it isn't signed in.
    pub usage_limits: Option<Option<crate::util::usage_limits::Info>>,
}

#[derive(Clone, Debug, Default)]
pub struct Store {
    pub directory: String,
    pub sessions: HashMap<String, SessionInfo>,
    pub family: HashMap<String, Vec<String>>,
    pub active: HashMap<String, bool>,
    pub messages: HashMap<String, Vec<Message>>,
    pub message_cursor: HashMap<String, Option<String>>,
    pub pending: HashMap<String, Vec<InboxItem>>,
    pub permissions: HashMap<String, Vec<PermissionRequest>>,
    pub forms: HashMap<String, Vec<(FormInfo, Option<LocationRef>)>>,
    pub locations: HashMap<String, LocationData>,
    /// Optimistic admissions awaiting their durable echo.
    pub outbox: HashSet<String>,
    /// Loaded resource markers (`session:<id>`, `session.message:<id>`, ...).
    pub loaded: HashSet<String>,
    /// Shells observed per location.
    pub generation: u64,
    /// Location catalogs that were loaded or are loading (`hasLocation`): events refetch only these.
    pub requested: HashSet<(String, Catalog)>,
    /// `store.session.missing`: sessions the server reported deleted or not found.
    pub missing: HashSet<String>,
    /// `deletionEpoch`: bumped by every [`Store::mark_deleted`]; a sync remembers it when it starts.
    pub deletion_epoch: u64,
    /// `deletedAt`: the epoch each deleted session was marked at (at most [`DELETED_SESSION_LIMIT`]), and the
    /// marks oldest first (an entry re-marked later is stale there).
    deleted_at: HashMap<String, u64>,
    deleted_order: std::collections::VecDeque<(String, u64)>,
    /// `store.job`: running background jobs, for the session trees that synced them, in the order they arrived.
    /// Settled jobs are removed.
    pub jobs: Vec<JobInfo>,
    /// `store.jobTree`: job IDs the server listed for each synced tree root (it filters descendants itself), plus IDs
    /// that events added for owners known to be in the tree. Loaded session info only reaches direct children, so
    /// walking parents alone would drop a grandchild's jobs.
    pub job_tree: HashMap<String, HashSet<String>>,
    /// `jobUpdates`: job events that arrive while a tree's list is in flight, applied over its response (the latest
    /// info, or `None` once settled). A tree is in flight while it has an entry.
    job_updates: HashMap<String, Vec<(String, Option<JobInfo>)>>,
    /// Trees invalidated while their list was in flight: they list again once it settles.
    job_stale: HashSet<String>,
}

/// `DELETED_SESSION_LIMIT`.
pub const DELETED_SESSION_LIMIT: usize = 512;

impl Store {
    pub fn new(directory: &str) -> Store {
        Store {
            directory: directory.to_string(),
            ..Default::default()
        }
    }

    pub fn location(&self, dir: Option<&str>) -> Option<&LocationData> {
        self.locations.get(dir.unwrap_or(&self.directory))
    }

    pub fn location_mut(&mut self, dir: &str) -> &mut LocationData {
        self.locations.entry(dir.to_string()).or_default()
    }

    /// Records that a location catalog is being loaded.
    pub fn mark_requested(&mut self, dir: &str, cat: Catalog) {
        self.requested.insert((dir.to_string(), cat));
    }

    /// `hasLocation`: the catalog was loaded or is loading for this location.
    pub fn catalog_active(&self, dir: &str, cat: Catalog) -> bool {
        if self.requested.contains(&(dir.to_string(), cat)) {
            return true;
        }
        let Some(l) = self.locations.get(dir) else {
            return false;
        };
        match cat {
            Catalog::Agents => l.agents.is_some(),
            Catalog::Commands => l.commands.is_some(),
            Catalog::Models => l.models.is_some(),
            Catalog::Providers => l.providers.is_some(),
            Catalog::References => l.references.is_some(),
            Catalog::Skills => l.skills.is_some(),
            Catalog::Mcp => l.mcp.is_some(),
            Catalog::Integrations => l.integrations.is_some(),
            Catalog::Vcs => l.vcs.is_some(),
            Catalog::Shells => false,
            Catalog::UsageLimits => l.usage_limits.is_some(),
        }
    }

    /// `refreshLocation`: reload a catalog only where it was loaded or is loading.
    fn refresh_catalog(&self, fx: &mut Vec<Effect>, dir: &str, cat: Catalog) {
        if self.catalog_active(dir, cat) {
            fx.push(Effect::Catalog(dir.to_string(), cat));
        }
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        self.sessions.get(id)
    }

    /// Sessions sorted by `time.updated` desc.
    pub fn session_list(&self) -> Vec<&SessionInfo> {
        let mut v: Vec<&SessionInfo> = self.sessions.values().collect();
        v.sort_by(|a, b| b.time.updated.cmp(&a.time.updated).then(a.id.cmp(&b.id)));
        v
    }

    pub fn messages(&self, id: &str) -> &[Message] {
        self.messages.get(id).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn status(&self, id: &str) -> &'static str {
        if self.active.get(id).copied().unwrap_or(false) {
            "running"
        } else {
            "idle"
        }
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.active.get(id).copied().unwrap_or(false)
    }

    pub fn root(&self, id: &str) -> String {
        let mut current = id.to_string();
        let mut parent = self.sessions.get(id).and_then(|s| s.parent_id.clone());
        let mut seen: HashSet<String> = HashSet::from([id.to_string()]);
        while let Some(p) = parent {
            if !seen.insert(p.clone()) {
                break;
            }
            current = p.clone();
            parent = self.sessions.get(&p).and_then(|s| s.parent_id.clone());
        }
        current
    }

    pub fn family_of(&self, id: &str) -> Vec<String> {
        self.family.get(&self.root(id)).cloned().unwrap_or_default()
    }

    fn register(&mut self, id: &str) {
        if !self.sessions.contains_key(id) {
            return;
        }
        let root = self.root(id);
        if id != root
            && let Some(orphans) = self.family.remove(id)
        {
            let members = self.family.entry(root.clone()).or_default();
            for o in orphans {
                if !members.contains(&o) {
                    members.push(o);
                }
            }
        }
        let fam = self.family.entry(root).or_default();
        if !fam.iter().any(|x| x == id) {
            fam.push(id.to_string());
        }
    }

    /// `clearDeleted`.
    pub fn clear_deleted(&mut self, id: &str) {
        self.deleted_at.remove(id);
        self.missing.remove(id);
    }

    /// `markDeleted`: a `session.deleted` event or a `SessionNotFound` answer. The session leaves the store, and a
    /// sync that started before this drops its answer, so the session can't come back. A session still being
    /// created here (outbox) is left alone.
    pub fn mark_deleted(&mut self, id: &str) {
        if self.outbox.contains(id) {
            return;
        }
        self.deletion_epoch += 1;
        let epoch = self.deletion_epoch;
        self.deleted_at.insert(id.to_string(), epoch);
        self.deleted_order.push_back((id.to_string(), epoch));
        while self.deleted_at.len() > DELETED_SESSION_LIMIT {
            let Some((oldest, at)) = self.deleted_order.pop_front() else {
                break;
            };
            if self.deleted_at.get(&oldest) == Some(&at) {
                self.deleted_at.remove(&oldest);
                self.missing.remove(&oldest);
            }
        }
        if self.deleted_order.len() > DELETED_SESSION_LIMIT * 4 {
            let live = &self.deleted_at;
            self.deleted_order
                .retain(|(id, at)| live.get(id) == Some(at));
        }
        self.missing.insert(id.to_string());
        self.remove_session(id);
    }

    /// The session was marked deleted after a sync that started at epoch `started` (`deletedAt > started`).
    pub fn deleted_since(&self, id: &str, started: u64) -> bool {
        self.deleted_at.get(id).copied().unwrap_or(0) > started
    }

    /// `session.missing`.
    pub fn is_missing(&self, id: &str) -> bool {
        self.missing.contains(id)
    }

    pub fn remember(&mut self, info: SessionInfo) {
        let id = info.id.clone();
        self.clear_deleted(&id);
        self.sessions.insert(id.clone(), info);
        self.loaded.insert(format!("session:{id}"));
        self.register(&id);
    }

    pub fn remove_session(&mut self, id: &str) {
        self.remove_job_tree(id);
        for item in self.pending.get(id).cloned().unwrap_or_default() {
            self.outbox.remove(&item.id);
        }
        self.sessions.remove(id);
        self.active.remove(id);
        self.messages.remove(id);
        self.message_cursor.remove(id);
        self.pending.remove(id);
        self.permissions.remove(id);
        self.forms.remove(id);
        self.loaded.retain(|k| !k.ends_with(&format!(":{id}")));
        let mut empty = Vec::new();
        for (root, fam) in self.family.iter_mut() {
            fam.retain(|x| x != id);
            if fam.is_empty() {
                empty.push(root.clone());
            }
        }
        for r in empty {
            self.family.remove(&r);
        }
    }

    // ---- background jobs (`data.job`) -------------------------------------------------------------

    pub fn remove_form(&mut self, sid: &str, fid: &str) {
        if let Some(list) = self.forms.get_mut(sid) {
            list.retain(|(f, _)| f.id != fid);
        }
    }

    /// Pending permission requests for a session family (first = shown).
    pub fn permissions_for(&self, sid: &str) -> Vec<&PermissionRequest> {
        self.permissions
            .get(sid)
            .map(|v| v.iter().collect())
            .unwrap_or_default()
    }

    pub fn forms_for(&self, sid: &str) -> Vec<&FormInfo> {
        self.forms
            .get(sid)
            .map(|v| v.iter().map(|(f, _)| f).collect())
            .unwrap_or_default()
    }

    /// Global (MCP elicitation) forms plus home-route forms for the default location.
    pub fn global_forms(&self) -> Vec<(&FormInfo, Option<&LocationRef>)> {
        self.forms
            .get("global")
            .map(|v| v.iter().map(|(f, l)| (f, l.as_ref())).collect())
            .unwrap_or_default()
    }

    /// Optimistic prompt admission (`data.session.prompt`).
    pub fn admit_prompt(&mut self, sid: &str, id: &str, text: &str, agents: Value, delivery: &str) {
        self.admit_prompt_files(sid, id, text, agents, &[], delivery);
    }

    /// [`Store::admit_prompt`] with the prompt's attachments: inline `data:` base64 files render at
    /// once (`optimisticFiles`); file URIs wait for the server's echo.
    pub fn admit_prompt_files(
        &mut self,
        sid: &str,
        id: &str,
        text: &str,
        agents: Value,
        files: &[Value],
        delivery: &str,
    ) {
        if self.messages(sid).iter().any(|m| m.id == id) {
            return;
        }
        self.outbox.insert(id.to_string());
        let mut payload = json!({ "text": text });
        if agents.as_array().is_some_and(|a| !a.is_empty()) {
            payload["agents"] = agents;
        }
        let inline: Vec<Value> = files.iter().filter_map(optimistic_file).collect();
        if !inline.is_empty() {
            payload["files"] = json!(inline);
        }
        self.admit_local(InboxItem {
            id: id.to_string(),
            session_id: sid.to_string(),
            time: MessageTime {
                created: crate::util::locale::now_ms(),
                ..Default::default()
            },
            kind: "user".into(),
            payload,
            delivery: delivery.to_string(),
        });
    }

    /// Roll back an unacknowledged optimistic admission.
    pub fn rollback_prompt(&mut self, sid: &str, id: &str) {
        if self.outbox.remove(id) {
            self.retract_local(sid, id);
        }
    }

    /// Optimistic session creation.
    pub fn admit_session(
        &mut self,
        id: &str,
        location: LocationRef,
        agent: Option<String>,
        model: Option<ModelRef>,
    ) {
        self.clear_deleted(id);
        if self.sessions.contains_key(id) {
            return;
        }
        let now = crate::util::locale::now_ms();
        let project = self
            .location(Some(&location.directory))
            .and_then(|l| l.info.as_ref())
            .map(|i| i.project.id.clone())
            .unwrap_or_default();
        self.outbox.insert(id.to_string());
        self.remember(SessionInfo {
            id: id.to_string(),
            project_id: project,
            agent,
            model,
            time: SessionTime {
                created: now,
                updated: now,
                ..Default::default()
            },
            location,
            ..Default::default()
        });
        self.loaded.insert(format!("session.family:{id}"));
        self.loaded.insert(format!("session.pending:{id}"));
        self.loaded.insert(format!("session.message:{id}"));
    }
}

/// `optimisticFiles`: an inline `data:<mime>;base64,` attachment as a projected file.
fn optimistic_file(file: &Value) -> Option<Value> {
    let uri = file.get("uri")?.as_str()?;
    let rest = uri.strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    let mut parts = header.split(';');
    let mime = parts
        .next()
        .filter(|m| !m.is_empty())
        .unwrap_or("application/octet-stream");
    if !parts.any(|p| p.eq_ignore_ascii_case("base64")) {
        return None;
    }
    let mut item = json!({ "data": data, "mime": mime, "source": { "type": "inline" } });
    for k in ["name", "description", "mention"] {
        if let Some(v) = file.get(k).filter(|v| !v.is_null()) {
            item[k] = v.clone();
        }
    }
    Some(item)
}

#[cfg(test)]
mod tests;
