//! Composer state and the entry lists behind its Subagents, Shell and Terminals tabs.

use super::jobs::{owned_jobs, script_label, session_family};
use super::{BusyCounts, Composer, ScriptEntry, SubagentEntry};
use crate::app::App;
use crate::util::locale::{self, titlecase};

impl App {
    /// `composerVisible` (2.3.1, #64343): a permission prompt wins over the composer, both the one a subagent session
    /// opens by default and one the user opened (`self.composer` is kept, so it comes back once the prompt is
    /// answered).
    pub fn composer_open(&self) -> bool {
        self.active_permission().is_none()
            && (self.composer.is_some()
                || (self.session().is_some_and(|s| s.parent_id.is_some())
                    && self.active_form().is_none()))
    }

    pub fn composer_tabs(&self) -> Vec<(&'static str, &'static str)> {
        let mut v = Vec::new();
        if self
            .session_id()
            .is_some_and(|sid| self.busy_counts(sid).scripts > 0)
        {
            v.push(("scripts", "Scripts"));
        }
        v.extend([("subagents", "Subagents"), ("shell", "Shell")]);
        if self.terminals_available {
            v.push(("terminals", "Terminals"));
        }
        v
    }

    pub(super) fn composer_state(&self) -> Composer {
        let mut state = self.composer.clone().unwrap_or(Composer {
            tab: "subagents".into(),
            selected: 0,
        });
        if state.tab == "scripts" && self.script_entries().is_empty() {
            state.tab = "subagents".into();
            state.selected = 0;
        }
        state
    }

    pub fn script_entries(&self) -> Vec<ScriptEntry> {
        let Some(sid) = self.session_id() else {
            return vec![];
        };
        if self
            .session()
            .is_some_and(|session| session.parent_id.is_some())
        {
            return vec![];
        }
        let messages = self.store.messages(sid);
        self.store
            .jobs_for(sid)
            .into_iter()
            .filter(|job| {
                job.kind == "codemode" && job.status == "running" && job.session_id == sid
            })
            .map(|job| ScriptEntry {
                id: job.id.clone(),
                label: script_label(messages, job),
                started_at: job.time.started,
            })
            .collect()
    }

    pub(super) fn script_elapsed(started_at: u64) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let elapsed = now.saturating_sub(started_at);
        if elapsed < 60_000 {
            format!("{}s", elapsed / 1_000)
        } else {
            locale::duration(elapsed.min(i64::MAX as u64) as i64)
        }
    }

    /// The parent of a session in loaded session info.
    fn parent_of(&self, id: &str) -> Option<String> {
        self.store.session(id).and_then(|s| s.parent_id.clone())
    }

    /// `busyCounts({ sessionID })`: running Code Mode scripts the session owns, subagents in its family that run or
    /// own a running job, and its running shell commands (the location's in-flight shells).
    pub fn busy_counts(&self, sid: &str) -> BusyCounts {
        let jobs = self.store.jobs_for(sid);
        let scripts = if self
            .store
            .session(sid)
            .is_some_and(|session| session.parent_id.is_some())
        {
            0
        } else {
            jobs.iter()
                .filter(|j| j.kind == "codemode" && j.status == "running" && j.session_id == sid)
                .count()
        };
        let subagents = self
            .store
            .family_of(sid)
            .iter()
            .filter(|id| {
                *id != sid
                    && (self.store.is_running(id)
                        || !owned_jobs(&jobs, id, |s| self.parent_of(s)).is_empty())
            })
            .count();
        let shells = self
            .loc()
            .map(|l| {
                l.shells
                    .iter()
                    .filter(|sh| {
                        sh.metadata
                            .as_ref()
                            .and_then(|m| m.get("sessionID"))
                            .and_then(|v| v.as_str())
                            == Some(sid)
                    })
                    .count()
            })
            .unwrap_or(0);
        BusyCounts {
            scripts,
            subagents,
            shells,
        }
    }

    pub fn subagent_entries(&self) -> Vec<SubagentEntry> {
        let Some(sid) = self.session_id() else {
            return vec![];
        };
        let sessions: Vec<(String, Option<String>)> = self
            .store
            .session_list()
            .iter()
            .map(|s| (s.id.clone(), s.parent_id.clone()))
            .collect();
        let tree = self.store.jobs_for(&self.store.root(sid));
        let re = regex::Regex::new(r"@(\w+) subagent").expect("constant regex pattern is valid");
        session_family(&sessions, sid)
            .into_iter()
            .filter_map(|(id, prefix)| {
                let s = self.store.session(&id)?;
                let title = s.display_title();
                let m = re
                    .captures(&title)
                    .map(|c| (c[0].to_string(), c[1].to_string()));
                let agent = match (&s.agent, &m) {
                    (Some(a), _) => titlecase(a),
                    (None, Some((_, a))) => titlecase(a),
                    _ => "Subagent".into(),
                };
                let title = match &m {
                    Some((all, _)) => {
                        let t = title.replace(all.as_str(), "").trim().to_string();
                        if t.is_empty() { title.clone() } else { t }
                    }
                    None => title,
                };
                let running = self.store.is_running(&id);
                let jobs = owned_jobs(&tree, &id, |s| self.parent_of(s))
                    .into_iter()
                    .map(|j| j.id.clone())
                    .collect();
                Some(SubagentEntry {
                    current: id == sid,
                    id,
                    agent,
                    title,
                    running,
                    jobs,
                    prefix,
                })
            })
            .filter(|e| self.subagents_active == e.active())
            .collect()
    }

    pub(super) fn shell_entries(&self) -> Vec<(String, String)> {
        let sid = self.session_id().unwrap_or("");
        self.store
            .locations
            .values()
            .flat_map(|l| l.shells.iter())
            .filter(|s| {
                s.status == "running"
                    && s.metadata
                        .as_ref()
                        .and_then(|m| m.get("sessionID"))
                        .and_then(|v| v.as_str())
                        .is_none_or(|x| x == sid)
            })
            .map(|s| {
                (
                    s.id.clone(),
                    s.command.lines().next().unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    pub(super) fn terminal_entries(&self) -> Vec<(String, String)> {
        let Some(sid) = self.session_id() else {
            return vec![];
        };
        let mut v: Vec<(String, String)> = self
            .session_terminals(sid)
            .0
            .iter()
            .filter_map(|t| {
                let id = t.get("id")?.as_str()?.to_string();
                let title = t
                    .get("foregroundProcess")
                    .and_then(|x| x.as_str())
                    .or(t.get("title").and_then(|x| x.as_str()))
                    .unwrap_or("Terminal")
                    .to_string();
                Some((id, title))
            })
            .collect();
        v.push(("new".into(), "+ New terminal".into()));
        v
    }
}
