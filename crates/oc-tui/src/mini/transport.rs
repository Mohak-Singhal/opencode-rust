//! The session transport (`src/mini/stream-v2.transport.ts`, `stream-v2.fragment.ts`,
//! `stream-v2.image.ts`, `session-data.ts`, `stream.ts`): reduces V2 events and projected messages
//! into scrollback commits and footer updates. This is the synchronous core; the runtime performs the
//! HTTP work (hydration, settling, admission) and feeds results in.

use super::subagents::SubagentTracker;
use super::tool::{normalize_tool, tool_display_content, tool_output_text, tool_view};
use super::types::*;
use crate::api::types::{Event, FormInfo, PermissionRequest};
use crate::store::decode_event;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod commits;
mod events;
mod fragments;
mod output;
mod render;
mod stream_events;

pub use commits::{
    CATALOG_EVENTS, blocker_status, event_id_from_message, message_id_from_event, pending_prompt,
    pick_blocker_view, tool_commit, tool_final_phase, tool_image_commits, user_image_commits,
};
use commits::{
    compaction_commit, compaction_error, compaction_summary, data_str, error_message, shell_commit,
    shell_terminal, skill_commit,
};
use fragments::key;
pub use fragments::{FragmentUpdate, Fragments, Restore, fragment_ref};

/// Output of the transport to the footer and runtime.
#[derive(Clone, Debug)]
pub enum Out {
    Commit(Box<StreamCommit>),
    Patch(FooterPatch),
    View(FooterView),
    Subagent(SubagentState),
    Queued(Vec<QueuedPrompt>),
    Title(String),
    CatalogRefresh,
    /// Ask the runtime to run an async subagent job.
    Job(super::subagents::Job),
}

// --- fragments ------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct ToolTrack {
    part: ToolPart,
    output: String,
    version: u32,
    started: bool,
}

/// The process-local wait for a prompt turn (`Wait`).
#[derive(Clone, Debug, Default)]
pub struct Wait {
    pub message_id: String,
    pub failure_message_id: String,
    pub promoted: bool,
    pub promotion_observed: bool,
    pub interrupted: bool,
    pub failure_rendered: bool,
    pub terminal_error: Option<String>,
}

/// An active direct shell call (`ShellWait`).
#[derive(Clone, Debug, Default)]
pub struct ShellWait {
    pub event_id: String,
    pub message_id: String,
    pub id: Option<String>,
    pub resolved: bool,
}

pub struct Transport {
    pub session_id: String,
    pub directory: Option<String>,
    pub thinking: bool,
    pub tools: bool,
    pub replay: bool,
    pub permissions: Vec<MiniPermission>,
    pub forms: Vec<MiniForm>,
    pub global_forms: Vec<MiniForm>,
    pub view: FooterView,
    message_ids: HashSet<String>,
    promoted: HashSet<String>,
    image_ids: HashSet<String>,
    pub fragments: Fragments,
    tracks: HashMap<String, ToolTrack>,
    tool_sources: HashMap<String, ToolPart>,
    finished_tools: HashSet<String>,
    tool_messages: HashSet<String>,
    quiet_text: indexmap::IndexMap<String, Vec<(String, String)>>,
    skill_messages: HashSet<String>,
    shell_commands: HashMap<String, String>,
    shell_started: HashSet<String>,
    shell_ended: HashSet<String>,
    pub shell_wait: Option<ShellWait>,
    pub wait: Option<Wait>,
    pub connected: bool,
    pub closed: bool,
    pub initial: bool,
    pub root_active: bool,
    pub execution_epoch: u64,
    errors: HashSet<String>,
    pending: indexmap::IndexMap<String, (QueuedPrompt, Vec<Value>)>,
    admitted: HashSet<String>,
    step_model: Option<ModelSel>,
    active_compaction: Option<String>,
    synced_pending: Option<Vec<String>>,
    /// Commits are not remembered for replay while hydrating (initial) or replaying.
    pub buffering: bool,
    pub subagents: SubagentTracker,
    pub out: Vec<Out>,
    /// Local rows for resize replay (`onCommit` → `rememberLocal`).
    pub remembered: Vec<StreamCommit>,
    /// Context limits by `provider\0model` (`contextLimit(model)`).
    pub context_limits: HashMap<String, f64>,
}

impl Transport {
    pub fn new(
        session_id: &str,
        directory: Option<String>,
        thinking: bool,
        tools: bool,
        replay: bool,
    ) -> Transport {
        Transport {
            session_id: session_id.into(),
            subagents: SubagentTracker::new(session_id, thinking, directory.clone()),
            directory,
            thinking,
            tools,
            replay,
            permissions: Vec::new(),
            forms: Vec::new(),
            global_forms: Vec::new(),
            view: FooterView::Prompt,
            message_ids: HashSet::new(),
            promoted: HashSet::new(),
            image_ids: HashSet::new(),
            fragments: Fragments::default(),
            tracks: HashMap::new(),
            tool_sources: HashMap::new(),
            finished_tools: HashSet::new(),
            tool_messages: HashSet::new(),
            quiet_text: indexmap::IndexMap::new(),
            skill_messages: HashSet::new(),
            shell_commands: HashMap::new(),
            shell_started: HashSet::new(),
            shell_ended: HashSet::new(),
            shell_wait: None,
            wait: None,
            connected: false,
            closed: false,
            initial: true,
            root_active: false,
            execution_epoch: 0,
            errors: HashSet::new(),
            pending: indexmap::IndexMap::new(),
            admitted: HashSet::new(),
            step_model: None,
            active_compaction: None,
            synced_pending: None,
            buffering: false,
            out: Vec::new(),
            remembered: Vec::new(),
            context_limits: HashMap::new(),
        }
    }

    fn push_subagent_jobs(&mut self, jobs: Vec<super::subagents::Job>) {
        for j in jobs {
            self.out.push(Out::Job(j));
        }
        if self.subagents.take_dirty() {
            let snap = self.subagents.snapshot();
            self.out.push(Out::Subagent(snap));
            self.sync_blockers();
        }
    }

    /// A subagent job finished (hydrations, discovery).
    pub fn subagent_result(&mut self, result: super::subagents::JobResult) {
        let jobs = self.subagents.apply(result);
        self.push_subagent_jobs(jobs);
    }

    pub fn subagent_select(&mut self, session_id: Option<String>) {
        let jobs = self.subagents.select(session_id);
        self.push_subagent_jobs(jobs);
        let snap = self.subagents.snapshot();
        self.out.push(Out::Subagent(snap));
    }

    /// Clear per-projection state before a resize replay.
    pub fn reset_projection(&mut self) {
        self.message_ids.clear();
        self.image_ids.clear();
        self.fragments.clear();
        self.tracks.clear();
        self.tool_sources.clear();
        self.finished_tools.clear();
        self.tool_messages.clear();
        self.quiet_text.clear();
        self.skill_messages.clear();
        self.shell_commands.clear();
        self.shell_started.clear();
        self.active_compaction = None;
        self.shell_ended.clear();
        self.errors.clear();
    }

    /// Re-append local rows after a resize replay (`performResizeReplay`).
    pub fn replay_local(&mut self, rows: &[StreamCommit]) -> Vec<StreamCommit> {
        let mut out = Vec::new();
        for c in rows {
            if let (Some(_), Some(m), Some(p)) = (&c.image, &c.message_id, &c.part_id) {
                let k = key(m, p);
                if self.image_ids.contains(&k) {
                    continue;
                }
                self.image_ids.insert(k);
                out.push(c.clone());
                continue;
            }
            if let (Some(m), Some(p)) = (&c.message_id, &c.part_id)
                && matches!(c.kind, EntryKind::Assistant | EntryKind::Reasoning)
            {
                let prefix = if c.kind == EntryKind::Reasoning {
                    "Thinking: "
                } else {
                    ""
                };
                let text = c.text.strip_prefix(prefix).unwrap_or(&c.text).to_string();
                match self.fragments.restore(m, p, &text) {
                    Restore::Covered => continue,
                    Restore::Append(suffix) => {
                        if !suffix.is_empty() {
                            out.push(if suffix == text {
                                c.clone()
                            } else {
                                StreamCommit {
                                    text: suffix,
                                    ..c.clone()
                                }
                            });
                        }
                        continue;
                    }
                    Restore::Conflict => {}
                }
            }
            if c.kind == EntryKind::Error
                && let Some(m) = &c.message_id
            {
                if self.errors.contains(m) {
                    continue;
                }
                self.errors.insert(m.clone());
                out.push(c.clone());
                continue;
            }
            if c.message_id
                .as_ref()
                .is_some_and(|m| self.message_ids.contains(m))
            {
                continue;
            }
            out.push(c.clone());
        }
        out
    }

    pub fn settle_form(&mut self, session_id: &str, form_id: &str) {
        if session_id == self.session_id {
            self.forms.retain(|f| f.form.id != form_id);
        } else if session_id == "global" {
            self.global_forms.retain(|f| f.form.id != form_id);
        } else {
            self.subagents.settle_form(session_id, form_id);
        }
        self.sync_blockers();
    }

    pub fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }
}

/// `permissionSourceKey` of a tool-sourced permission.
pub fn permission_source_key(r: &PermissionRequest) -> Option<String> {
    let s = r.source.as_ref()?;
    if s.get("type").and_then(|t| t.as_str()) != Some("tool") {
        return None;
    }
    Some(key(
        s.get("messageID")
            .and_then(|m| m.as_str())
            .unwrap_or_default(),
        s.get("id").and_then(|m| m.as_str()).unwrap_or_default(),
    ))
}
