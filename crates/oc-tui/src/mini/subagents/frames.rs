//! Child transcript frames: metadata, user prompts, tool frames, and rebuilding from messages.

use super::{CHILD_FRAME_LIMIT, Child, SubagentTracker, s, source_key, text};
use crate::mini::tool::{normalize_tool, tool_display_content, tool_output_text};
use crate::mini::transport::{
    fragment_ref, tool_commit, tool_final_phase, tool_image_commits, user_image_commits,
};
use crate::mini::types::{EntryKind, Phase, Source, StreamCommit, ToolPart, ToolStatus};
use serde_json::Value;

impl SubagentTracker {
    pub(super) fn touch(child: &mut Child, ts: i64) {
        child.last_updated = child.last_updated.max(ts);
    }

    pub(super) fn set_frame(child: &mut Child, key: String, commit: StreamCommit) {
        if let Some(f) = child.frames.iter_mut().find(|f| f.0 == key) {
            f.1 = commit;
            return;
        }
        child.frames.push((key, commit));
        if child.frames.len() > CHILD_FRAME_LIMIT {
            let n = child.frames.len() - CHILD_FRAME_LIMIT;
            child.frames.drain(..n);
        }
    }

    pub(super) fn apply_meta(child: &mut Child, meta: Option<&Value>) {
        let Some(meta) = meta else { return };
        if let Some(agent) = text(meta.get("agent")) {
            child.label = crate::util::locale::titlecase(&agent);
        }
        if let Some(d) = text(meta.get("description")) {
            child.description = d;
        }
    }

    pub(super) fn user_frame(child: &mut Child, message_id: &str, prompt: &Value) -> bool {
        if child.message_ids.contains(message_id) {
            return false;
        }
        child.message_ids.insert(message_id.into());
        let t = s(prompt, "text");
        if !t.trim().is_empty() {
            Self::set_frame(
                child,
                format!("user:{message_id}"),
                StreamCommit {
                    kind: EntryKind::User,
                    source: Source::System,
                    text: t.into(),
                    phase: Phase::Start,
                    message_id: Some(message_id.into()),
                    ..Default::default()
                },
            );
        }
        let files = prompt
            .get("files")
            .and_then(|f| f.as_array())
            .cloned()
            .unwrap_or_default();
        for c in user_image_commits(message_id, &files) {
            let k = source_key(message_id, c.part_id.as_deref().unwrap_or(""));
            Self::set_frame(child, k, c);
        }
        true
    }

    pub(super) fn child_tool(
        child: &mut Child,
        item: &ToolPart,
        message_id: &str,
        directory: Option<&str>,
    ) {
        let part = normalize_tool(item);
        let key = source_key(message_id, &part.id);
        let frame = format!("tool:{key}");
        child.tool_sources.insert(key.clone(), part.clone());
        if part.status == ToolStatus::Streaming {
            child.tools.insert(key, part);
            return;
        }
        let current = child.tools.get(&key).cloned();
        let output = tool_output_text(&part.name, tool_display_content(&part));
        if part.status == ToolStatus::Running {
            let ready = part.name != "websearch"
                || part.metadata.get("provider").is_some_and(|p| p.is_string());
            let awaiting = current.as_ref().is_some_and(|c| {
                c.name == "websearch"
                    && c.status == ToolStatus::Running
                    && !c.metadata.get("provider").is_some_and(|p| p.is_string())
            });
            if ready
                && (current.is_none()
                    || current
                        .as_ref()
                        .is_some_and(|c| c.status == ToolStatus::Streaming)
                    || awaiting)
            {
                Self::set_frame(
                    child,
                    frame.clone(),
                    tool_commit(&part, message_id, Phase::Start, None, directory, 0),
                );
            }
            if !output.is_empty() {
                Self::set_frame(
                    child,
                    frame,
                    tool_commit(
                        &part,
                        message_id,
                        Phase::Progress,
                        Some(&output),
                        directory,
                        0,
                    ),
                );
            }
            child.tools.insert(key, part);
            return;
        }
        child.finished_tools.insert(key.clone());
        child.tools.remove(&key);
        let partial = part.status == ToolStatus::Error && !output.is_empty();
        if partial {
            Self::set_frame(
                child,
                frame.clone(),
                tool_commit(
                    &part,
                    message_id,
                    Phase::Progress,
                    Some(&output),
                    directory,
                    0,
                ),
            );
        }
        Self::set_frame(
            child,
            if partial {
                format!("{frame}:final")
            } else {
                frame
            },
            tool_commit(
                &part,
                message_id,
                tool_final_phase(&part),
                None,
                directory,
                0,
            ),
        );
        for c in tool_image_commits(&part, message_id) {
            let k = source_key(message_id, c.part_id.as_deref().unwrap_or(""));
            Self::set_frame(child, k, c);
        }
    }

    pub(super) fn rebuild(&mut self, sid: &str, messages: &[Value]) {
        let thinking = self.thinking;
        let directory = self.directory.clone();
        let Some(child) = self.children.get_mut(sid) else {
            return;
        };
        child.frames.clear();
        child.fragments.clear();
        child.finished_tools.clear();
        child.tool_sources.clear();
        child.message_ids.clear();
        for m in messages {
            let id = s(m, "id").to_string();
            match s(m, "type") {
                "user" => {
                    child.prompts.remove(&id);
                    Self::user_frame(child, &id, m);
                }
                "assistant" => {
                    child.message_ids.insert(id.clone());
                    let (mut to, mut ro) = (0, 0);
                    for item in m
                        .get("content")
                        .and_then(|c| c.as_array())
                        .into_iter()
                        .flatten()
                    {
                        match s(item, "type") {
                            "text" => {
                                let (mm, p) = fragment_ref(&id, "text", to);
                                to += 1;
                                let u = child.fragments.project(&mm, &p, s(item, "text"), true);
                                Self::set_frame(
                                    child,
                                    u.key,
                                    StreamCommit {
                                        kind: EntryKind::Assistant,
                                        source: Source::Assistant,
                                        text: s(item, "text").into(),
                                        phase: Phase::Progress,
                                        message_id: Some(id.clone()),
                                        part_id: Some(p),
                                        ..Default::default()
                                    },
                                );
                            }
                            "reasoning" => {
                                let (mm, p) = fragment_ref(&id, "reasoning", ro);
                                ro += 1;
                                let u = child.fragments.project(&mm, &p, s(item, "text"), true);
                                if thinking {
                                    Self::set_frame(
                                        child,
                                        u.key,
                                        StreamCommit {
                                            kind: EntryKind::Reasoning,
                                            source: Source::Reasoning,
                                            text: format!("Thinking: {}", s(item, "text")),
                                            phase: Phase::Progress,
                                            message_id: Some(id.clone()),
                                            part_id: Some(p),
                                            ..Default::default()
                                        },
                                    );
                                }
                            }
                            _ => Self::child_tool(
                                child,
                                &ToolPart::from_value(item),
                                &id,
                                directory.as_deref(),
                            ),
                        }
                    }
                    if let Some(e) = m.get("error").filter(|e| !e.is_null()) {
                        Self::set_frame(
                            child,
                            format!("error:{id}"),
                            StreamCommit {
                                kind: EntryKind::Error,
                                source: Source::System,
                                text: s(e, "message").into(),
                                phase: Phase::Start,
                                message_id: Some(id.clone()),
                                ..Default::default()
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }
}
