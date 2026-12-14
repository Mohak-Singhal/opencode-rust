//! Scrollback commit builders for tools, images, shell output, skills, and compaction, plus id and pending-prompt helpers.

use crate::mini::tool::{normalize_tool, tool_display_content, tool_output_text, tool_view};
use crate::mini::types::{
    Delivery, EntryKind, FooterView, MiniForm, MiniPermission, Phase, QueuedPrompt, Source,
    StreamCommit, ToolPart, ToolStateKind, ToolStatus,
};
use serde_json::Value;

/// `toolCommit(part, messageID, phase, value, directory, version)`.
pub fn tool_commit(
    input: &ToolPart,
    message_id: &str,
    phase: Phase,
    value: Option<&str>,
    directory: Option<&str>,
    version: u32,
) -> StreamCommit {
    let part = normalize_tool(input);
    let status = part.status;
    let output = if status == ToolStatus::Streaming {
        String::new()
    } else {
        tool_output_text(&part.name, tool_display_content(&part))
    };
    let partial = status == ToolStatus::Error && phase == Phase::Progress && value.is_some();
    let text = if status == ToolStatus::Running || partial {
        value.map(str::to_string).unwrap_or_else(|| {
            if part.name == "subagent" {
                "running subagent".into()
            } else {
                format!("running {}", part.name)
            }
        })
    } else if status == ToolStatus::Completed {
        value.map(str::to_string).unwrap_or(output)
    } else if status == ToolStatus::Error {
        part.error_message()
    } else {
        String::new()
    };
    StreamCommit {
        kind: EntryKind::Tool,
        source: Source::Tool,
        text,
        phase,
        message_id: Some(message_id.into()),
        part_id: Some(format!(
            "prt_{}{}",
            part.id,
            if version > 0 {
                format!(":snapshot:{version}")
            } else {
                String::new()
            }
        )),
        tool: Some(part.name.clone()),
        directory: directory.map(str::to_string),
        tool_state: Some(if status == ToolStatus::Error && !partial {
            ToolStateKind::Error
        } else if status == ToolStatus::Completed {
            ToolStateKind::Completed
        } else {
            ToolStateKind::Running
        }),
        tool_error: (status == ToolStatus::Error && !partial).then(|| part.error_message()),
        part: Some(part),
        ..Default::default()
    }
}

/// `toolFinalPhase(part)`.
pub fn tool_final_phase(part: &ToolPart) -> Phase {
    let tool = normalize_tool(part);
    if tool.status != ToolStatus::Completed {
        return Phase::Final;
    }
    if tool_view(Some(&tool.name)).output && !tool_output_text(&tool.name, &tool.content).is_empty()
    {
        Phase::Progress
    } else {
        Phase::Final
    }
}

pub(super) fn data_str<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or_default()
}

/// `pickBlockerView`.
pub fn pick_blocker_view(
    permission: Option<&MiniPermission>,
    form: Option<&MiniForm>,
) -> FooterView {
    if let Some(p) = permission {
        return FooterView::Permission(Box::new(p.clone()));
    }
    if let Some(f) = form {
        return FooterView::Form(Box::new(f.clone()));
    }
    FooterView::Prompt
}

/// `blockerStatus`.
pub fn blocker_status(view: &FooterView) -> &'static str {
    match view {
        FooterView::Permission(_) => "awaiting permission",
        FooterView::Form(_) => "awaiting form",
        FooterView::Prompt => "",
    }
}

pub(super) fn error_message(error: &Value) -> String {
    let m = data_str(error, "message");
    if !m.is_empty() {
        return m.into();
    }
    let t = data_str(error, "_tag");
    if !t.is_empty() {
        return t.into();
    }
    "Session execution failed".into()
}

/// `userImageCommits`: inline image files as caption entries.
pub fn user_image_commits(message_id: &str, files: &[Value]) -> Vec<StreamCommit> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for f in files {
        let mime = data_str(f, "mime");
        if !mime.starts_with("image/") {
            continue;
        }
        let data = data_str(f, "data");
        if seen.iter().any(|s| s == data) {
            continue;
        }
        seen.push(data.to_string());
        let index = out.len();
        let text = f
            .get("name")
            .and_then(|n| n.as_str())
            .map(str::to_string)
            .or_else(|| {
                f.get("mention")
                    .and_then(|m| m.get("text"))
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
            })
            .unwrap_or(format!("[Image {}]", index + 1));
        out.push(StreamCommit {
            kind: EntryKind::User,
            source: Source::System,
            text,
            image: Some(format!("data:{mime};base64,{data}")),
            phase: Phase::Final,
            message_id: Some(message_id.into()),
            part_id: Some(format!("image:{index}")),
            ..Default::default()
        });
    }
    out
}

/// `toolImageCommits`.
pub fn tool_image_commits(part: &ToolPart, message_id: &str) -> Vec<StreamCommit> {
    tool_display_content(part)
        .iter()
        .filter(|c| {
            data_str(c, "type") == "file"
                && data_str(c, "mime").starts_with("image/")
                && data_str(c, "uri").starts_with("data:image/")
        })
        .enumerate()
        .map(|(i, c)| StreamCommit {
            kind: EntryKind::Tool,
            source: Source::Tool,
            text: c
                .get("name")
                .and_then(|n| n.as_str())
                .map(str::to_string)
                .unwrap_or(format!("[Image {}]", i + 1)),
            image: Some(data_str(c, "uri").into()),
            phase: Phase::Final,
            message_id: Some(message_id.into()),
            part_id: Some(format!("prt_{}:image:{i}", part.id)),
            ..Default::default()
        })
        .collect()
}

pub(super) fn shell_commit(
    id: &str,
    command: &str,
    text: &str,
    phase: Phase,
    state: ToolStateKind,
    error: Option<String>,
) -> StreamCommit {
    StreamCommit {
        kind: EntryKind::Tool,
        source: Source::Tool,
        part_id: Some(format!("shell:{id}")),
        tool: Some("shell".into()),
        shell: Some(command.into()),
        text: text.into(),
        phase,
        tool_state: Some(state),
        tool_error: error,
        ..Default::default()
    }
}

/// `shellTerminal(id, command, shell, output)`.
pub(super) fn shell_terminal(
    id: &str,
    command: &str,
    shell: &Value,
    output: &Value,
) -> Vec<StreamCommit> {
    let out = data_str(output, "output");
    let cursor = output.get("cursor").and_then(|c| c.as_i64()).unwrap_or(0);
    let size = output.get("size").and_then(|c| c.as_i64()).unwrap_or(0);
    let truncated = output
        .get("truncated")
        .and_then(|c| c.as_bool())
        .unwrap_or(false);
    let incomplete = truncated || cursor < size;
    let text = format!(
        "{out}{}",
        if incomplete {
            format!(
                "{}[output truncated]",
                if out.ends_with('\n') || out.is_empty() {
                    ""
                } else {
                    "\n"
                }
            )
        } else {
            String::new()
        }
    );
    let status = data_str(shell, "status");
    let exit = shell.get("exit");
    let exit_zero = exit.and_then(|e| e.as_i64()) == Some(0);
    let error = if status == "exited" && exit_zero {
        None
    } else if status == "exited" {
        Some(format!(
            "Shell exited with code {}",
            exit.map(super::super::util::js_string)
                .filter(|s| !s.is_empty() && s != "null")
                .unwrap_or("unknown".into())
        ))
    } else {
        Some(format!("Shell {status}"))
    };
    match error {
        None => vec![shell_commit(
            id,
            command,
            &text,
            Phase::Progress,
            ToolStateKind::Completed,
            None,
        )],
        Some(e) => {
            let mut v = Vec::new();
            if !text.is_empty() {
                v.push(shell_commit(
                    id,
                    command,
                    &text,
                    Phase::Progress,
                    ToolStateKind::Running,
                    None,
                ));
            }
            v.push(shell_commit(
                id,
                command,
                &e,
                Phase::Final,
                ToolStateKind::Error,
                Some(e.clone()),
            ));
            v
        }
    }
}

pub(super) fn skill_commit(message_id: &str, name: &str, skill_id: &str) -> StreamCommit {
    StreamCommit {
        kind: EntryKind::System,
        source: Source::System,
        message_id: Some(message_id.into()),
        part_id: Some(format!("skill:{skill_id}")),
        text: format!("→ Skill \"{name}\""),
        phase: Phase::Start,
        ..Default::default()
    }
}

pub(super) fn compaction_commit(message_id: &str) -> StreamCommit {
    StreamCommit {
        kind: EntryKind::System,
        source: Source::System,
        message_id: Some(message_id.into()),
        part_id: Some("compaction:header".into()),
        text: "Compaction".into(),
        phase: Phase::Start,
        compaction: true,
        ..Default::default()
    }
}

pub(super) fn compaction_summary(message_id: &str, text: &str, phase: Phase) -> StreamCommit {
    StreamCommit {
        kind: EntryKind::Assistant,
        source: Source::Assistant,
        message_id: Some(message_id.into()),
        part_id: Some("compaction:summary".into()),
        text: text.into(),
        phase,
        ..Default::default()
    }
}

pub(super) fn compaction_error(message_id: &str, text: &str) -> StreamCommit {
    StreamCommit {
        kind: EntryKind::Error,
        source: Source::System,
        message_id: Some(message_id.into()),
        part_id: Some("compaction:error".into()),
        text: text.into(),
        phase: Phase::Start,
        ..Default::default()
    }
}

/// `messageIDFromEvent(id)`: `evt_…` → `msg_…`.
pub fn message_id_from_event(id: &str) -> String {
    match id.strip_prefix("evt_") {
        Some(rest) => format!("msg_{rest}"),
        None => id.to_string(),
    }
}

/// `eventIDFromMessage(id)`.
pub fn event_id_from_message(id: &str) -> String {
    match id.strip_prefix("msg_") {
        Some(rest) => format!("evt_{rest}"),
        None => id.to_string(),
    }
}

pub const CATALOG_EVENTS: [&str; 8] = [
    "provider.updated",
    "model.updated",
    "integration.updated",
    "credential.switched",
    "agent.updated",
    "command.updated",
    "skill.updated",
    "reference.updated",
];

/// `pendingPrompt(item)` from an inbox item (`{id, type, payload, delivery}`).
pub fn pending_prompt(item: &Value) -> Option<(QueuedPrompt, Vec<Value>)> {
    if data_str(item, "type") != "user" {
        return None;
    }
    let id = data_str(item, "id").to_string();
    let payload = item.get("payload").cloned().unwrap_or(Value::Null);
    let mut prompt = super::super::session_shared::message_prompt(&payload);
    prompt.message_id = Some(id.clone());
    let skills = payload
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
    let files = payload
        .get("files")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    Some((
        QueuedPrompt {
            message_id: id,
            prompt,
            delivery: Delivery::parse(data_str(item, "delivery")),
            skills,
        },
        files,
    ))
}
