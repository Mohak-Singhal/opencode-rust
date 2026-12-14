//! Background jobs (`data.job`): tree membership, job list sync, job events, and session eviction.

use super::Store;
use crate::api::types::{InboxItem, JobInfo, Message};
use std::collections::HashSet;

impl Store {
    /// `withinTree`: whether a session is the ancestor or one of its descendants, by the parents in loaded session
    /// info.
    fn within_tree(&self, session: &str, ancestor: &str) -> bool {
        let mut seen = HashSet::new();
        let mut current = Some(session.to_string());
        while let Some(c) = current {
            if c == ancestor {
                return true;
            }
            if !seen.insert(c.clone()) {
                return false;
            }
            current = self.sessions.get(&c).and_then(|s| s.parent_id.clone());
        }
        false
    }

    /// `jobWithin`: a subagent job's session is the parent of the child it runs, so either can place it in a tree.
    fn job_within(&self, job: &JobInfo, ancestor: &str) -> bool {
        self.within_tree(&job.session_id, ancestor)
            || (job.kind == "subagent"
                && job
                    .child_session_id
                    .as_deref()
                    .is_some_and(|c| self.within_tree(c, ancestor)))
    }

    /// `data.job.list(sessionID)`: running jobs owned by the session or any session below it: a synced tree's listed
    /// members, plus jobs whose owner loaded session info places below it.
    pub fn jobs_for(&self, session: &str) -> Vec<&JobInfo> {
        let members = self.job_tree.get(session);
        self.jobs
            .iter()
            .filter(|j| members.is_some_and(|m| m.contains(&j.id)) || self.job_within(j, session))
            .collect()
    }

    /// Start `data.job.sync(rootID)` unless the tree is listed already or its list is in flight (which it joins).
    /// `true`: the caller requests the list and hands the answer to [`Store::apply_job_list`].
    pub fn job_sync_start(&mut self, root: &str) -> bool {
        if self.job_updates.contains_key(root) || self.loaded.contains(&format!("job:{root}")) {
            return false;
        }
        self.job_updates.insert(root.to_string(), vec![]);
        true
    }

    /// `data.job.invalidate(rootID)`: the next sync lists again (after the one in flight, if any).
    pub fn job_invalidate(&mut self, root: &str) {
        self.loaded.remove(&format!("job:{root}"));
        if self.job_updates.contains_key(root) {
            self.job_stale.insert(root.to_string());
        }
    }

    /// The answer to a tree's job list (`None`: the request failed). Events that arrived meanwhile win over it.
    /// `true`: the tree was invalidated while the list was in flight, so it lists again.
    pub fn apply_job_list(&mut self, root: &str, list: Option<Vec<JobInfo>>) -> bool {
        // A tree forgotten meanwhile (its session was deleted) drops the answer.
        let Some(updates) = self.job_updates.remove(root) else {
            return false;
        };
        let stale = self.job_stale.remove(root);
        let Some(list) = list else { return stale };
        let listed: HashSet<String> = list.iter().map(|j| j.id.clone()).collect();
        let mut next: Vec<JobInfo> = list;
        for (id, info) in updates {
            match info {
                None => next.retain(|j| j.id != id),
                Some(info) => {
                    if listed.contains(&id) || self.job_within(&info, root) {
                        match next.iter_mut().find(|j| j.id == id) {
                            Some(j) => *j = info,
                            None => next.push(info),
                        }
                    }
                }
            }
        }
        let previous = self.job_tree.get(root).cloned().unwrap_or_default();
        let keep: HashSet<&str> = next.iter().map(|j| j.id.as_str()).collect();
        let drop: HashSet<String> = self
            .jobs
            .iter()
            .filter(|j| {
                !keep.contains(j.id.as_str())
                    && (previous.contains(&j.id) || self.job_within(j, root))
            })
            .map(|j| j.id.clone())
            .collect();
        self.jobs.retain(|j| !drop.contains(&j.id));
        let members: HashSet<String> = next.iter().map(|j| j.id.clone()).collect();
        for job in next {
            match self.jobs.iter_mut().find(|j| j.id == job.id) {
                Some(j) => *j = job,
                None => self.jobs.push(job),
            }
        }
        self.job_tree.insert(root.to_string(), members);
        if !stale {
            self.loaded.insert(format!("job:{root}"));
        }
        stale
    }

    /// `experimental.job.updated`: a running job joins the trees it is within; a settled one leaves the store.
    pub(super) fn apply_job(&mut self, info: JobInfo) {
        let running = info.status == "running";
        for updates in self.job_updates.values_mut() {
            let value = running.then(|| info.clone());
            match updates.iter_mut().find(|(id, _)| *id == info.id) {
                Some(entry) => entry.1 = value,
                None => updates.push((info.id.clone(), value)),
            }
        }
        if !running {
            if !self.jobs.iter().any(|j| j.id == info.id) {
                return;
            }
            self.jobs.retain(|j| j.id != info.id);
            for members in self.job_tree.values_mut() {
                members.remove(&info.id);
            }
            return;
        }
        let roots: Vec<String> = self
            .job_tree
            .keys()
            .filter(|root| self.job_within(&info, root))
            .cloned()
            .collect();
        for root in roots {
            self.job_tree
                .get_mut(&root)
                .map(|m| m.insert(info.id.clone()));
        }
        match self.jobs.iter_mut().find(|j| j.id == info.id) {
            Some(j) => *j = info,
            None => self.jobs.push(info),
        }
    }

    /// `removeJobTree`: a deleted root forgets its tree and the jobs listed for it.
    pub(super) fn remove_job_tree(&mut self, root: &str) {
        self.job_updates.remove(root);
        self.job_stale.remove(root);
        self.loaded.remove(&format!("job:{root}"));
        let Some(members) = self.job_tree.remove(root) else {
            return;
        };
        self.jobs.retain(|j| !members.contains(&j.id));
    }

    /// Clear heavy cached data for a session (retention eviction).
    pub fn evict(&mut self, id: &str) {
        let keep_pending: Vec<InboxItem> = self
            .pending
            .get(id)
            .map(|p| {
                p.iter()
                    .filter(|i| self.outbox.contains(&i.id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let keep_msgs: Vec<Message> = self
            .messages
            .get(id)
            .map(|p| {
                p.iter()
                    .filter(|i| self.outbox.contains(&i.id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.messages.remove(id);
        self.message_cursor.remove(id);
        self.pending.remove(id);
        self.loaded.remove(&format!("session.message:{id}"));
        self.loaded.remove(&format!("session.pending:{id}"));
        if !keep_msgs.is_empty() {
            self.messages.insert(id.to_string(), keep_msgs);
        }
        if !keep_pending.is_empty() {
            self.pending.insert(id.to_string(), keep_pending);
        }
    }
}
