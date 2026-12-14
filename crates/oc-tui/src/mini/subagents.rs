//! The subagent tracker (`src/mini/stream-v2.subagent.ts` `createSubagentTracker`): child sessions
//! of the root session as footer tabs, their transcripts (frames) and blockers. HTTP work is returned
//! as [`Job`]s for the runtime; results come back through [`SubagentTracker::apply`].

use super::tool::{normalize_tool, tool_display_content, tool_output_text};
use super::transport::{
    Fragments, fragment_ref, tool_commit, tool_final_phase, tool_image_commits, user_image_commits,
};
use super::types::*;
use crate::api::types::{Event, FormInfo, PermissionRequest, SessionInfo};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod frames;
mod reduce;
mod results;

const CHILD_FRAME_LIMIT: usize = 80;
const CHILD_EVENT_BUFFER_LIMIT: usize = 64;
const FAMILY_LIST_LIMIT: usize = 100;
const FALLBACK_LABEL: &str = "Subagent";

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// `message.list(desc, 80)` + `inbox.list` of a child.
    HydrateChild(String),
    /// `permission.list` + `session.form.list` of a child.
    HydrateBlockers(String),
    /// `session.get` lineage walk for an unknown session.
    Discover(String),
    /// `session.list({ parentID })` of an owner (family index).
    Family(String),
}

#[derive(Clone, Debug)]
pub enum JobResult {
    Child {
        session_id: String,
        messages_desc: Vec<Value>,
        inbox: Vec<Value>,
    },
    ChildFailed(String),
    Blockers {
        session_id: String,
        permissions: Vec<PermissionRequest>,
        forms: Vec<FormInfo>,
    },
    Discovered {
        session_id: String,
        lineage: Vec<SessionInfo>,
    },
    DiscoverFailed(String),
    Family {
        owner: String,
        sessions: Vec<SessionInfo>,
    },
}

#[derive(Clone, Debug)]
struct Child {
    session_id: String,
    label: String,
    description: String,
    status: SubagentStatus,
    title: Option<String>,
    last_updated: i64,
    frames: Vec<(String, StreamCommit)>,
    fragments: Fragments,
    tools: HashMap<String, ToolPart>,
    tool_sources: HashMap<String, ToolPart>,
    finished_tools: HashSet<String>,
    permissions: Vec<MiniPermission>,
    forms: Vec<MiniForm>,
    message_ids: HashSet<String>,
    prompts: HashMap<String, Value>,
    hydrated: bool,
    hydrating: bool,
    buffered: Vec<Event>,
    detail_stale: bool,
}

fn source_key(message_id: &str, id: &str) -> String {
    format!("{message_id}\u{0}{id}")
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or_default()
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// `childSessionID(metadata)`.
fn child_session_id(metadata: Option<&Value>) -> Option<(String, bool)> {
    let m = metadata?;
    let sid = text(m.get("sessionID"))?;
    if !sid.starts_with("ses") {
        return None;
    }
    match m.get("status").and_then(|x| x.as_str()) {
        Some("running") => Some((sid, true)),
        Some("completed") => Some((sid, false)),
        _ => None,
    }
}

pub struct SubagentTracker {
    session_id: String,
    thinking: bool,
    directory: Option<String>,
    children: indexmap::IndexMap<String, Child>,
    pending_calls: HashMap<String, Value>,
    checked: Vec<String>,
    pending_events: HashMap<String, Vec<Event>>,
    discovering: HashSet<String>,
    family_seen: HashSet<String>,
    selected: Option<String>,
    dirty: bool,
}

impl SubagentTracker {
    pub fn new(session_id: &str, thinking: bool, directory: Option<String>) -> SubagentTracker {
        SubagentTracker {
            session_id: session_id.into(),
            thinking,
            directory,
            children: indexmap::IndexMap::new(),
            pending_calls: HashMap::new(),
            checked: Vec::new(),
            pending_events: HashMap::new(),
            discovering: HashSet::new(),
            family_seen: HashSet::new(),
            selected: None,
            dirty: false,
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn emit(&mut self) {
        self.dirty = true;
    }

    fn notify_detail(&mut self, sid: &str) {
        if self.selected.as_deref() == Some(sid) {
            self.dirty = true;
        }
    }

    fn admit(&mut self, sid: &str) -> bool {
        if !self.children.contains_key(sid) {
            if self.children.len() >= FAMILY_LIST_LIMIT {
                return false;
            }
            self.children.insert(
                sid.into(),
                Child {
                    session_id: sid.into(),
                    label: FALLBACK_LABEL.into(),
                    description: String::new(),
                    status: SubagentStatus::Running,
                    title: None,
                    last_updated: 0,
                    frames: Vec::new(),
                    fragments: Fragments::default(),
                    tools: HashMap::new(),
                    tool_sources: HashMap::new(),
                    finished_tools: HashSet::new(),
                    permissions: Vec::new(),
                    forms: Vec::new(),
                    message_ids: HashSet::new(),
                    prompts: HashMap::new(),
                    hydrated: false,
                    hydrating: false,
                    buffered: Vec::new(),
                    detail_stale: false,
                },
            );
        }
        if let Some(buffered) = self.pending_events.remove(sid) {
            for e in buffered {
                self.reduce(sid, &e);
            }
        }
        true
    }

    /// `main(event)` for root-session events.
    pub fn main(&mut self, event: &Event) -> Vec<Job> {
        let data = &event.data;
        let k = source_key(s(data, "assistantMessageID"), s(data, "id"));
        match event.kind.as_str() {
            "session.tool.input.started" => {
                if super::util::canonical_tool_name(s(data, "name")) == "subagent" {
                    self.pending_calls
                        .insert(k, Value::Object(Default::default()));
                }
                return vec![];
            }
            "session.tool.called" => {
                if self.pending_calls.contains_key(&k) {
                    self.pending_calls
                        .insert(k, data.get("input").cloned().unwrap_or(Value::Null));
                }
                return vec![];
            }
            "session.tool.progress" | "session.tool.success" | "session.tool.failed" => {}
            _ => return vec![],
        }
        let pending = self.pending_calls.get(&k).cloned();
        if event.kind != "session.tool.progress" {
            self.pending_calls.remove(&k);
        }
        let Some((sid, running)) = child_session_id(data.get("metadata")) else {
            return vec![];
        };
        if !self.admit(&sid) {
            return vec![];
        }
        let child = self.children.get_mut(&sid).unwrap();
        Self::apply_meta(child, pending.as_ref());
        if event.kind == "session.tool.success" && running {
            child.status = SubagentStatus::Running;
        }
        if event.kind == "session.tool.success"
            && !running
            && child.status == SubagentStatus::Running
        {
            child.status = SubagentStatus::Completed;
        }
        Self::touch(child, event.created);
        let mut jobs = vec![Job::HydrateBlockers(sid.clone())];
        if !child.hydrated && !child.hydrating {
            child.hydrating = true;
            jobs.push(Job::HydrateChild(sid.clone()));
        }
        self.emit();
        jobs
    }

    /// `foreign(sessionID, event)`.
    pub fn foreign(&mut self, sid: &str, event: &Event) -> Vec<Job> {
        if let Some(child) = self.children.get_mut(sid) {
            if child.hydrating {
                if child.buffered.len() < CHILD_EVENT_BUFFER_LIMIT {
                    child.buffered.push(event.clone());
                }
                return vec![];
            }
            self.reduce(sid, event);
            return vec![];
        }
        let mut jobs = Vec::new();
        if self.children.len() < FAMILY_LIST_LIMIT
            && !self.checked.iter().any(|c| c == sid)
            && sid != self.session_id
            && !self.discovering.contains(sid)
        {
            self.discovering.insert(sid.into());
            self.pending_events.insert(sid.into(), Vec::new());
            jobs.push(Job::Discover(sid.into()));
        }
        if let Some(b) = self.pending_events.get_mut(sid)
            && b.len() < CHILD_EVENT_BUFFER_LIMIT
        {
            b.push(event.clone());
        }
        jobs
    }

    /// `mainTool(item, active)` during hydration.
    fn main_tool(&mut self, item: &ToolPart, active: &Value) {
        let tool = normalize_tool(item);
        if tool.name != "subagent" || tool.status == ToolStatus::Streaming {
            return;
        }
        let Some((sid, running)) = child_session_id(Some(&tool.metadata)) else {
            return;
        };
        if !self.admit(&sid) {
            return;
        }
        let child = self.children.get_mut(&sid).unwrap();
        Self::apply_meta(child, Some(&tool.input));
        if child.status == SubagentStatus::Running {
            let still = running && active.get(&sid).is_some();
            child.status = if still {
                SubagentStatus::Running
            } else {
                SubagentStatus::Completed
            };
        }
        Self::touch(child, tool.completed.unwrap_or(tool.created));
    }

    /// `hydrate({ messages, active, reconnect })`.
    pub fn hydrate(&mut self, messages: &[Value], active: &Value, reconnect: bool) -> Vec<Job> {
        if reconnect {
            for c in self.children.values_mut() {
                c.hydrated = false;
                c.detail_stale = true;
            }
        }
        for m in messages {
            if s(m, "type") != "assistant" {
                continue;
            }
            for item in m
                .get("content")
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
            {
                if s(item, "type") == "tool" {
                    self.main_tool(&ToolPart::from_value(item), active);
                }
            }
        }
        self.family_seen.insert(self.session_id.clone());
        let mut jobs = vec![Job::Family(self.session_id.clone())];
        if let Some(o) = active.as_object() {
            for sid in o.keys() {
                if !self.children.contains_key(sid)
                    && sid != &self.session_id
                    && !self.discovering.contains(sid)
                {
                    self.discovering.insert(sid.clone());
                    self.pending_events.insert(sid.clone(), Vec::new());
                    jobs.push(Job::Discover(sid.clone()));
                }
            }
        }
        for c in self.children.values_mut() {
            if c.status == SubagentStatus::Running && active.get(&c.session_id).is_none() {
                c.status = SubagentStatus::Completed;
            }
            jobs.push(Job::HydrateBlockers(c.session_id.clone()));
        }
        if let Some(sel) = self.selected.clone()
            && let Some(c) = self.children.get_mut(&sel)
            && !c.hydrating
        {
            c.hydrating = true;
            jobs.push(Job::HydrateChild(sel));
        }
        if !self.children.is_empty() {
            self.emit();
        }
        jobs
    }

    /// `select(sessionID)`.
    pub fn select(&mut self, session_id: Option<String>) -> Vec<Job> {
        self.selected = session_id.clone();
        let mut jobs = Vec::new();
        if let Some(sid) = session_id
            && let Some(c) = self.children.get_mut(&sid)
            && !c.hydrated
            && !c.hydrating
        {
            c.hydrating = true;
            jobs.push(Job::HydrateChild(sid));
        }
        self.emit();
        jobs
    }

    pub fn settle_form(&mut self, session_id: &str, form_id: &str) {
        if let Some(c) = self.children.get_mut(session_id) {
            c.forms.retain(|f| f.form.id != form_id);
            self.emit();
        }
    }

    /// `snapshot()`.
    pub fn snapshot(&self) -> SubagentState {
        let mut children: Vec<&Child> = self.children.values().collect();
        children.sort_by(|a, b| {
            let active = (b.status == SubagentStatus::Running) as i32
                - (a.status == SubagentStatus::Running) as i32;
            if active != 0 {
                return active.cmp(&0);
            }
            b.last_updated.cmp(&a.last_updated)
        });
        let tabs = children
            .iter()
            .map(|c| SubagentTab {
                session_id: c.session_id.clone(),
                label: c.label.clone(),
                description: if !c.description.is_empty() {
                    c.description.clone()
                } else {
                    c.title.clone().unwrap_or_default()
                },
                status: c.status,
                title: c.title.clone(),
            })
            .collect();
        let mut details = indexmap::IndexMap::new();
        if let Some(sel) = &self.selected
            && let Some(c) = self.children.get(sel)
            && !c.detail_stale
        {
            details.insert(sel.clone(), c.frames.iter().map(|f| f.1.clone()).collect());
        }
        SubagentState {
            tabs,
            details,
            permissions: self
                .children
                .values()
                .flat_map(|c| c.permissions.clone())
                .collect(),
            forms: self
                .children
                .values()
                .flat_map(|c| c.forms.clone())
                .collect(),
        }
    }
}
