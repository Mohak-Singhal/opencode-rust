//! Applying the results of HTTP jobs (session, messages, permissions, forms).

use super::{FALLBACK_LABEL, FAMILY_LIST_LIMIT, Job, JobResult, SubagentTracker, s};
use crate::mini::types::{MiniForm, MiniPermission};
use serde_json::Value;

impl SubagentTracker {
    /// Apply a finished job.
    pub fn apply(&mut self, result: JobResult) -> Vec<Job> {
        let mut jobs = Vec::new();
        match result {
            JobResult::Child {
                session_id,
                messages_desc,
                inbox,
            } => {
                let Some(child) = self.children.get_mut(&session_id) else {
                    return jobs;
                };
                for item in &inbox {
                    if s(item, "type") == "user" {
                        child.prompts.insert(
                            s(item, "id").into(),
                            item.get("payload").cloned().unwrap_or(Value::Null),
                        );
                    }
                }
                let messages: Vec<Value> = messages_desc.into_iter().rev().collect();
                self.rebuild(&session_id, &messages);
                let Some(child) = self.children.get_mut(&session_id) else {
                    return jobs;
                };
                let sources = child.tool_sources.clone();
                for p in child.permissions.iter_mut() {
                    if p.tool.is_none() {
                        p.tool = super::super::transport::permission_source_key(&p.request)
                            .and_then(|k| sources.get(&k).cloned());
                    }
                }
                child.hydrating = false;
                let buffered = std::mem::take(&mut child.buffered);
                for e in buffered {
                    self.reduce(&session_id, &e);
                }
                let Some(child) = self.children.get_mut(&session_id) else {
                    return jobs;
                };
                child.hydrated = true;
                child.detail_stale = false;
                self.notify_detail(&session_id);
            }
            JobResult::ChildFailed(sid) => {
                if let Some(c) = self.children.get_mut(&sid) {
                    c.hydrating = false;
                    let buffered = std::mem::take(&mut c.buffered);
                    for e in buffered {
                        self.reduce(&sid, &e);
                    }
                }
            }
            JobResult::Blockers {
                session_id,
                permissions,
                forms,
            } => {
                let Some(child) = self.children.get_mut(&session_id) else {
                    return jobs;
                };
                child.permissions = permissions
                    .into_iter()
                    .map(|request| {
                        let tool = super::super::transport::permission_source_key(&request)
                            .and_then(|k| child.tool_sources.get(&k).cloned());
                        MiniPermission { request, tool }
                    })
                    .collect();
                child.forms = forms
                    .into_iter()
                    .map(|form| MiniForm {
                        form,
                        location: None,
                    })
                    .collect();
                self.emit();
            }
            JobResult::Discovered {
                session_id,
                lineage,
            } => {
                self.discovering.remove(&session_id);
                let root = self.session_id.clone();
                // The lineage runs from the discovered session up; adopt it when it reaches the root or a known child.
                let attach = lineage.iter().position(|sess| {
                    sess.parent_id.as_deref() == Some(root.as_str())
                        || sess
                            .parent_id
                            .as_ref()
                            .is_some_and(|p| self.children.contains_key(p))
                });
                match attach {
                    Some(i) => {
                        let buffered = self.pending_events.remove(&session_id).unwrap_or_default();
                        for sess in lineage[..=i].iter().rev() {
                            if !self.admit(&sess.id) {
                                break;
                            }
                            let c = self
                                .children
                                .get_mut(&sess.id)
                                .expect("child session was registered before");
                            if let Some(a) = &sess.agent {
                                c.label = crate::util::locale::titlecase(a);
                            }
                            c.title = sess.title.clone();
                            Self::touch(c, sess.time.updated);
                        }
                        if self.children.contains_key(&session_id) {
                            for e in buffered {
                                self.reduce(&session_id, &e);
                            }
                            self.emit();
                            jobs.push(Job::HydrateBlockers(session_id.clone()));
                            if let Some(c) = self.children.get_mut(&session_id)
                                && !c.hydrating
                            {
                                c.hydrating = true;
                                jobs.push(Job::HydrateChild(session_id));
                            }
                        }
                    }
                    None => {
                        self.pending_events.remove(&session_id);
                        self.checked.retain(|c| c != &session_id);
                        self.checked.push(session_id);
                        if self.checked.len() > FAMILY_LIST_LIMIT {
                            self.checked.remove(0);
                        }
                    }
                }
            }
            JobResult::DiscoverFailed(sid) => {
                self.discovering.remove(&sid);
                self.pending_events.remove(&sid);
            }
            JobResult::Family { owner: _, sessions } => {
                for sess in sessions {
                    if self.family_seen.contains(&sess.id)
                        || self.children.len() >= FAMILY_LIST_LIMIT
                    {
                        continue;
                    }
                    self.family_seen.insert(sess.id.clone());
                    if !self.admit(&sess.id) {
                        break;
                    }
                    let c = self
                        .children
                        .get_mut(&sess.id)
                        .expect("child session was registered before");
                    if let Some(a) = &sess.agent
                        && c.label == FALLBACK_LABEL
                    {
                        c.label = crate::util::locale::titlecase(a);
                    }
                    if c.title.is_none() {
                        c.title = sess.title.clone();
                    }
                    Self::touch(c, sess.time.updated);
                    jobs.push(Job::Family(sess.id.clone()));
                    jobs.push(Job::HydrateBlockers(sess.id.clone()));
                }
                if !self.children.is_empty() {
                    self.emit();
                }
            }
        }
        jobs
    }
}
