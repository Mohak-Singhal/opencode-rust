//! Rendering tools and messages into commits, and hydration from projected messages.

use super::commits::{
    blocker_status, compaction_commit, compaction_error, compaction_summary, data_str,
    error_message, pending_prompt, shell_commit, shell_terminal, skill_commit, tool_commit,
    tool_final_phase, tool_image_commits,
};
use super::fragments::{fragment_ref, key};
use super::{ToolTrack, Transport, permission_source_key};
use crate::api::types::{FormInfo, PermissionRequest};
use crate::mini::tool::{normalize_tool, tool_display_content, tool_output_text};
use crate::mini::types::{
    EntryKind, FooterPatch, FooterPhase, MiniForm, MiniPermission, Phase, Source, StreamCommit,
    ToolPart, ToolStateKind, ToolStatus,
};
use serde_json::Value;
use std::collections::HashSet;

impl Transport {
    /// `renderTool(messageID, item, render)`.
    pub fn render_tool(&mut self, message_id: &str, item: &ToolPart, render: bool) {
        let mut render = render;
        if !self.show_tools() {
            self.remember_tool_message(message_id);
            render = false;
        }
        let part = normalize_tool(item);
        let k = key(message_id, &part.id);
        if self.finished_tools.contains(&k) {
            if self.source_pending(&k) {
                self.tool_sources.insert(k, part);
            } else {
                self.tool_sources.remove(&k);
            }
            return;
        }
        self.tool_sources.insert(k.clone(), part.clone());
        if part.status == ToolStatus::Streaming {
            self.tracks.insert(
                k,
                ToolTrack {
                    part,
                    output: String::new(),
                    version: 0,
                    started: false,
                },
            );
            return;
        }
        let current = self.tracks.get(&k).cloned();
        let output = tool_output_text(&part.name, tool_display_content(&part));
        let prefix = current
            .as_ref()
            .is_some_and(|c| output.starts_with(&c.output));
        let version = match &current {
            Some(c) if !prefix => c.version + 1,
            Some(c) => c.version,
            None => 0,
        };
        let delta = match &current {
            Some(c) if prefix => output[c.output.len()..].to_string(),
            _ => output.clone(),
        };
        let dir = self.directory.clone();
        if part.status == ToolStatus::Running {
            let started = current.as_ref().is_some_and(|c| c.started);
            let ready = part.name != "websearch"
                || part.metadata.get("provider").is_some_and(|p| p.is_string());
            if render && !started && ready {
                let name = part.name.clone();
                self.write(
                    vec![tool_commit(
                        &part,
                        message_id,
                        Phase::Start,
                        None,
                        dir.as_deref(),
                        version,
                    )],
                    Some(FooterPatch {
                        phase: Some(FooterPhase::Running),
                        status: Some(format!("running {name}")),
                        ..Default::default()
                    }),
                );
            }
            if render && !delta.is_empty() {
                self.write(
                    vec![tool_commit(
                        &part,
                        message_id,
                        Phase::Progress,
                        Some(&delta),
                        dir.as_deref(),
                        version,
                    )],
                    None,
                );
            }
            self.tracks.insert(
                k,
                ToolTrack {
                    part,
                    output,
                    version,
                    started: started || (render && ready),
                },
            );
            return;
        }
        if render && !current.as_ref().is_some_and(|c| c.started) {
            self.write(
                vec![tool_commit(
                    &part,
                    message_id,
                    Phase::Start,
                    None,
                    dir.as_deref(),
                    version,
                )],
                None,
            );
        }
        self.finished_tools.insert(k.clone());
        self.tracks.remove(&k);
        if !self.source_pending(&k) {
            self.tool_sources.remove(&k);
        }
        let images = self.fresh_images(tool_image_commits(&part, message_id), render);
        if !render {
            return;
        }
        let phase = tool_final_phase(&part);
        if part.status == ToolStatus::Error && !delta.is_empty() {
            self.write(
                vec![tool_commit(
                    &part,
                    message_id,
                    Phase::Progress,
                    Some(&delta),
                    dir.as_deref(),
                    version,
                )],
                None,
            );
        }
        let mut commits = vec![tool_commit(
            &part,
            message_id,
            phase,
            if phase == Phase::Progress {
                Some(&delta)
            } else {
                None
            },
            dir.as_deref(),
            version,
        )];
        commits.extend(images);
        self.write(commits, None);
    }

    /// `renderMessage(message, render)`.
    pub fn render_message(&mut self, message: &Value, render: bool) {
        let id = data_str(message, "id").to_string();
        match data_str(message, "type") {
            "user" => {
                let waiting = self.wait.as_ref().is_some_and(|w| w.message_id == id);
                let admitted = self.admitted.remove(&id);
                if self.wait.is_some()
                    && (admitted
                        || (waiting
                            && self
                                .wait
                                .as_ref()
                                .is_some_and(|w| w.failure_message_id == id)))
                {
                    self.promote_wait(false, Some(&id));
                }
                if self.pending.shift_remove(&id).is_some() {
                    self.sync_pending();
                }
                self.promoted.insert(id.clone());
                let files = message
                    .get("files")
                    .and_then(|f| f.as_array())
                    .cloned()
                    .unwrap_or_default();
                let skills: Vec<(String, String)> = message
                    .get("skills")
                    .and_then(|s| s.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|s| {
                                (
                                    data_str(s, "id").to_string(),
                                    data_str(s, "name").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.render_user(&id, data_str(message, "text"), &files, &skills, render);
            }
            "skill" => {
                if self.wait.as_ref().is_some_and(|w| w.message_id == id) {
                    self.promote_wait(false, None);
                }
                if !render || !self.show_tools() || self.skill_messages.contains(&id) {
                    self.skill_messages.insert(id);
                    return;
                }
                self.skill_messages.insert(id.clone());
                let name = data_str(message, "name").to_string();
                self.write(vec![skill_commit(&id, &name, &id)], None);
            }
            "shell" => {
                let shell_id = data_str(message, "shellID").to_string();
                let command = data_str(message, "command").to_string();
                self.shell_commands
                    .insert(shell_id.clone(), command.clone());
                if let Some(w) = self.shell_wait.as_mut()
                    && w.message_id == id
                {
                    w.id = Some(shell_id.clone());
                }
                let completed = message
                    .get("time")
                    .and_then(|t| t.get("completed"))
                    .is_some_and(|c| !c.is_null());
                if !render {
                    if completed {
                        self.shell_started.insert(shell_id.clone());
                        self.shell_ended.insert(shell_id);
                    }
                    return;
                }
                if !self.shell_started.contains(&shell_id) {
                    self.shell_started.insert(shell_id.clone());
                    self.write(
                        vec![shell_commit(
                            &shell_id,
                            &command,
                            "running shell",
                            Phase::Start,
                            ToolStateKind::Running,
                            None,
                        )],
                        None,
                    );
                }
                if completed
                    && let Some(output) = message.get("output").filter(|o| !o.is_null())
                    && !self.shell_ended.contains(&shell_id)
                {
                    self.shell_ended.insert(shell_id.clone());
                    let commits = shell_terminal(&shell_id, &command, message, output);
                    self.write(commits, None);
                }
                if completed
                    && let Some(w) = self.shell_wait.as_mut()
                    && w.id.as_deref() == Some(&shell_id)
                {
                    w.resolved = true;
                }
            }
            "compaction" => {
                let visible = self.message_ids.contains(&id);
                self.message_ids.insert(id.clone());
                let status = data_str(message, "status");
                if status == "running" {
                    self.active_compaction = Some(id.clone());
                }
                if status != "running" && self.active_compaction.as_deref() == Some(&id) {
                    self.active_compaction = None;
                }
                if visible {
                    return;
                }
                if status == "failed" {
                    let err = message.get("error").cloned().unwrap_or(Value::Null);
                    if render && data_str(&err, "type") != "aborted" {
                        self.write(
                            vec![
                                compaction_commit(&id),
                                compaction_error(&id, data_str(&err, "message")),
                            ],
                            None,
                        );
                    }
                    return;
                }
                let summary = data_str(message, "summary").to_string();
                let show = render || status == "running";
                self.fragments
                    .project(&id, "compaction:summary", &summary, show);
                if !show {
                    return;
                }
                let mut commits = vec![compaction_commit(&id)];
                if !summary.is_empty() {
                    commits.push(compaction_summary(&id, &summary, Phase::Progress));
                }
                if status == "completed" {
                    commits.push(compaction_summary(&id, "", Phase::Final));
                }
                self.write(commits, None);
            }
            "assistant" => {
                self.message_ids.insert(id.clone());
                let content = message
                    .get("content")
                    .and_then(|c| c.as_array())
                    .cloned()
                    .unwrap_or_default();
                let has_tools = content.iter().any(|c| data_str(c, "type") == "tool");
                if has_tools {
                    self.remember_tool_message(&id);
                }
                let (mut text_ord, mut reasoning_ord) = (0, 0);
                for item in &content {
                    match data_str(item, "type") {
                        "text" => {
                            let (m, p) = fragment_ref(&id, "text", text_ord);
                            text_ord += 1;
                            let text = data_str(item, "text").to_string();
                            let visible = render && (self.show_tools() || !has_tools);
                            let update = self.fragments.project(&m, &p, &text, visible);
                            if visible && text.len() > update.previous.len() {
                                let slice = text
                                    .get(update.previous.len()..)
                                    .unwrap_or_default()
                                    .to_string();
                                self.write(
                                    vec![StreamCommit {
                                        kind: EntryKind::Assistant,
                                        source: Source::Assistant,
                                        text: slice,
                                        phase: Phase::Progress,
                                        message_id: Some(id.clone()),
                                        part_id: Some(p),
                                        ..Default::default()
                                    }],
                                    None,
                                );
                            }
                        }
                        "reasoning" => {
                            let (m, p) = fragment_ref(&id, "reasoning", reasoning_ord);
                            reasoning_ord += 1;
                            let text = data_str(item, "text").to_string();
                            let update = self.fragments.project(&m, &p, &text, render);
                            if render && self.thinking && text.len() > update.previous.len() {
                                let t = if update.previous.is_empty() {
                                    format!("Thinking: {text}")
                                } else {
                                    text.get(update.previous.len()..)
                                        .unwrap_or_default()
                                        .to_string()
                                };
                                self.write(
                                    vec![StreamCommit {
                                        kind: EntryKind::Reasoning,
                                        source: Source::Reasoning,
                                        text: t,
                                        phase: Phase::Progress,
                                        message_id: Some(id.clone()),
                                        part_id: Some(p),
                                        ..Default::default()
                                    }],
                                    None,
                                );
                            }
                        }
                        _ => {
                            let part = ToolPart::from_value(item);
                            self.render_tool(&id, &part, render);
                        }
                    }
                }
                if let Some(err) = message.get("error").filter(|e| !e.is_null())
                    && !self.errors.contains(&id)
                {
                    self.errors.insert(id.clone());
                    if !render {
                        return;
                    }
                    if let Some(w) = self.wait.as_mut() {
                        w.failure_rendered = true;
                    }
                    self.write(
                        vec![StreamCommit {
                            kind: EntryKind::Error,
                            source: Source::System,
                            text: error_message(err),
                            phase: Phase::Start,
                            message_id: Some(id),
                            ..Default::default()
                        }],
                        None,
                    );
                }
            }
            _ => {}
        }
    }

    /// Apply a hydration (`hydrate()` after its requests): projected messages (oldest first), the
    /// inbox, permissions (with their resolved tool sources), forms, global forms, active sessions.
    #[allow(clippy::too_many_arguments)]
    pub fn hydrate(
        &mut self,
        projected: &[Value],
        inbox: &[Value],
        permissions: Vec<PermissionRequest>,
        sources: &[Value],
        forms: Vec<FormInfo>,
        globals: Option<(Vec<FormInfo>, String)>,
        active: &Value,
        render: bool,
        reconnect: bool,
    ) {
        self.pending = inbox
            .iter()
            .filter_map(pending_prompt)
            .map(|(q, f)| (q.message_id.clone(), (q, f)))
            .collect();
        self.sync_pending();
        self.permissions = permissions
            .into_iter()
            .map(|request| MiniPermission {
                request,
                tool: None,
            })
            .collect();
        self.prune_tool_sources();
        for m in projected {
            self.render_message(m, render);
        }
        // Tool sources of pending permissions from fetched messages.
        let pending: HashSet<String> = self
            .permissions
            .iter()
            .filter_map(|p| permission_source_key(&p.request))
            .collect();
        for m in sources {
            if data_str(m, "type") != "assistant" {
                continue;
            }
            let mid = data_str(m, "id");
            for item in m
                .get("content")
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
            {
                if data_str(item, "type") != "tool" {
                    continue;
                }
                let k = key(mid, data_str(item, "id"));
                if pending.contains(&k) {
                    self.tool_sources
                        .insert(k, normalize_tool(&ToolPart::from_value(item)));
                }
            }
        }
        let sources = self.tool_sources.clone();
        for p in self.permissions.iter_mut() {
            p.tool = permission_source_key(&p.request).and_then(|k| sources.get(&k).cloned());
        }
        self.prune_tool_sources();
        self.forms = forms
            .into_iter()
            .map(|form| MiniForm {
                form,
                location: None,
            })
            .collect();
        self.global_forms = globals
            .map(|(list, dir)| {
                list.into_iter()
                    .filter(|f| f.session_id == "global")
                    .map(|form| MiniForm {
                        form,
                        location: Some(dir.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.root_active = active.get(&self.session_id).is_some();
        self.sync_blockers();
        let jobs = self.subagents.hydrate(projected, active, reconnect);
        self.push_subagent_jobs(jobs);
        let running = self.root_active;
        let status = if running {
            "assistant responding".to_string()
        } else {
            blocker_status(&self.view).to_string()
        };
        self.write(
            vec![],
            Some(FooterPatch {
                phase: Some(if running {
                    FooterPhase::Running
                } else {
                    FooterPhase::Idle
                }),
                status: Some(status),
                ..Default::default()
            }),
        );
    }
}
