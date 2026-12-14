//! Writing commits and footer patches, pending prompts, blocker sync, and buffered quiet text.

use super::commits::{
    blocker_status, pending_prompt, pick_blocker_view, skill_commit, user_image_commits,
};
use super::fragments::key;
use super::{Out, Transport, permission_source_key};
use crate::mini::types::{
    EntryKind, FooterPatch, FooterPhase, FooterView, Phase, Source, StreamCommit,
};
use serde_json::Value;

impl Transport {
    pub(super) fn show_tools(&self) -> bool {
        self.tools
    }

    /// `write(commits, patch)`.
    pub(super) fn write(&mut self, commits: Vec<StreamCommit>, patch: Option<FooterPatch>) {
        if self.closed {
            return;
        }
        if !self.initial && !self.buffering {
            for c in &commits {
                let remembered = match (&c.message_id, &c.part_id) {
                    (Some(m), Some(p))
                        if matches!(c.kind, EntryKind::Assistant | EntryKind::Reasoning) =>
                    {
                        let text = self.fragments.value(m, p).map(str::to_string);
                        let text = match (c.kind, text) {
                            (EntryKind::Reasoning, Some(t)) if !t.is_empty() => {
                                format!("Thinking: {t}")
                            }
                            (_, Some(t)) => t,
                            (_, None) => c.text.clone(),
                        };
                        StreamCommit { text, ..c.clone() }
                    }
                    _ => c.clone(),
                };
                self.remembered.push(remembered);
            }
        }
        for c in commits {
            self.out.push(Out::Commit(Box::new(c)));
        }
        if let Some(mut p) = patch {
            if p.status.is_some() && p.phase.is_none() {
                p.phase = Some(FooterPhase::Running);
            }
            self.out.push(Out::Patch(p));
        }
    }

    pub(super) fn patch(&mut self, phase: Option<FooterPhase>, status: Option<&str>) {
        self.write(
            vec![],
            Some(FooterPatch {
                phase,
                status: status.map(str::to_string),
                ..Default::default()
            }),
        );
    }

    /// `paintIdle(status)`.
    pub fn paint_idle(&mut self, status: &str) {
        self.root_active = false;
        self.patch(Some(FooterPhase::Idle), Some(status));
    }

    pub(super) fn sync_pending(&mut self) {
        let ids: Vec<String> = self
            .pending
            .values()
            .map(|(q, _)| format!("{}:{}", q.message_id, q.delivery.as_str()))
            .collect();
        if self.synced_pending.as_ref() == Some(&ids) {
            return;
        }
        self.synced_pending = Some(ids);
        self.out.push(Out::Queued(
            self.pending.values().map(|(q, _)| q.clone()).collect(),
        ));
    }

    pub(super) fn fresh_images(
        &mut self,
        commits: Vec<StreamCommit>,
        render: bool,
    ) -> Vec<StreamCommit> {
        commits
            .into_iter()
            .filter(|c| {
                let k = key(
                    c.message_id.as_deref().unwrap_or(""),
                    c.part_id.as_deref().unwrap_or(""),
                );
                if self.image_ids.contains(&k) {
                    return false;
                }
                self.image_ids.insert(k);
                render
            })
            .collect()
    }

    pub(super) fn render_user(
        &mut self,
        message_id: &str,
        text: &str,
        files: &[Value],
        skills: &[(String, String)],
        render: bool,
    ) {
        let visible = self.message_ids.contains(message_id);
        self.message_ids.insert(message_id.into());
        let images = self.fresh_images(user_image_commits(message_id, files), render);
        if !render {
            return;
        }
        let mut commits = Vec::new();
        if !visible && self.show_tools() {
            let mut seen = Vec::new();
            for (id, name) in skills {
                if seen.contains(id) {
                    continue;
                }
                seen.push(id.clone());
                commits.push(skill_commit(message_id, name, id));
            }
        }
        if !visible && !text.trim().is_empty() {
            commits.push(StreamCommit {
                kind: EntryKind::User,
                source: Source::System,
                text: text.into(),
                phase: Phase::Start,
                message_id: Some(message_id.into()),
                ..Default::default()
            });
        }
        commits.extend(images);
        self.write(commits, None);
    }

    /// `mergePending(item)`.
    pub fn merge_pending(&mut self, item: &Value) {
        let Some((prompt, files)) = pending_prompt(item) else {
            return;
        };
        if self.promoted.contains(&prompt.message_id) {
            let (id, text, skills) = (
                prompt.message_id.clone(),
                prompt.prompt.text.clone(),
                prompt.skills.clone(),
            );
            self.render_user(&id, &text, &files, &skills, true);
            return;
        }
        self.admitted.insert(prompt.message_id.clone());
        self.pending
            .insert(prompt.message_id.clone(), (prompt, files));
        self.sync_pending();
    }

    pub(super) fn promote_wait(&mut self, observed: bool, message_id: Option<&str>) {
        let Some(w) = self.wait.as_mut() else { return };
        let message_id = message_id
            .map(str::to_string)
            .unwrap_or(w.message_id.clone());
        let transition = message_id != w.failure_message_id
            || if observed {
                !w.promotion_observed
            } else {
                !w.promoted
            };
        w.promoted = true;
        if observed {
            w.promotion_observed = true;
        }
        if !transition {
            return;
        }
        w.failure_message_id = message_id;
        w.failure_rendered = false;
        w.terminal_error = None;
    }

    /// `syncBlockers()`.
    pub fn sync_blockers(&mut self) {
        if self.closed {
            return;
        }
        let descendant = self.subagents.snapshot();
        let permission = self
            .permissions
            .first()
            .or(descendant.permissions.first())
            .cloned();
        let form = self
            .forms
            .first()
            .or(descendant.forms.first())
            .or(self.global_forms.first())
            .cloned();
        let next = pick_blocker_view(permission.as_ref(), form.as_ref());
        if matches!(next, FooterView::Prompt) && matches!(self.view, FooterView::Prompt) {
            return;
        }
        if !matches!(next, FooterView::Prompt)
            && next.kind() == self.view.kind()
            && next.request_id() == self.view.request_id()
        {
            return;
        }
        self.view = next.clone();
        let patch = if matches!(next, FooterView::Prompt) {
            FooterPatch {
                phase: Some(if self.root_active {
                    FooterPhase::Running
                } else {
                    FooterPhase::Idle
                }),
                status: Some(blocker_status(&next).into()),
                ..Default::default()
            }
        } else {
            FooterPatch {
                phase: Some(FooterPhase::Running),
                status: Some(blocker_status(&next).into()),
                ..Default::default()
            }
        };
        self.out.push(Out::Patch(patch));
        self.out.push(Out::View(next));
    }

    pub(super) fn source_pending(&self, k: &str) -> bool {
        self.permissions
            .iter()
            .any(|r| permission_source_key(&r.request).as_deref() == Some(k))
    }

    pub(super) fn prune_tool_sources(&mut self) {
        let keys: Vec<String> = self.tool_sources.keys().cloned().collect();
        for k in keys {
            if !self.tracks.contains_key(&k) && !self.source_pending(&k) {
                self.tool_sources.remove(&k);
            }
        }
    }

    pub(super) fn remember_tool_message(&mut self, message_id: &str) {
        self.tool_messages.insert(message_id.into());
        self.quiet_text.shift_remove(message_id);
    }

    pub(super) fn buffer_quiet_text(
        &mut self,
        message_id: &str,
        part_id: &str,
        text: &str,
        replace: bool,
    ) {
        if text.is_empty() || self.tool_messages.contains(message_id) {
            return;
        }
        let parts = self.quiet_text.entry(message_id.into()).or_default();
        if let Some(cur) = parts.iter_mut().find(|p| p.0 == part_id) {
            cur.1 = if replace {
                text.into()
            } else {
                format!("{}{text}", cur.1)
            };
            return;
        }
        parts.push((part_id.into(), text.into()));
    }

    pub(super) fn flush_quiet_text(&mut self, message_id: &str) {
        let parts = self.quiet_text.shift_remove(message_id);
        let Some(parts) = parts else { return };
        if self.tool_messages.contains(message_id) {
            return;
        }
        let commits = parts
            .into_iter()
            .filter(|p| !p.1.is_empty())
            .map(|(part, text)| StreamCommit {
                kind: EntryKind::Assistant,
                source: Source::Assistant,
                text,
                phase: Phase::Progress,
                message_id: Some(message_id.into()),
                part_id: Some(part),
                ..Default::default()
            })
            .collect();
        self.write(commits, None);
    }
}
