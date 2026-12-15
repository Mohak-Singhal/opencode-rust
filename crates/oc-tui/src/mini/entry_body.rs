//! Scrollback entry bodies and flags (`src/mini/entry.body.ts`).

use super::mono::{mono_prefix, mono_tool_text};
use super::tool::{EntryBody, ToolSnapshot, tool_entry_body};
use super::types::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryFlags {
    pub start_on_new_line: bool,
    pub trailing_newline: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BodyOptions {
    pub shell_output: Option<bool>,
    pub mono: bool,
}

fn clean_run_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn text_body(content: String) -> EntryBody {
    if content.is_empty() {
        EntryBody::None
    } else {
        EntryBody::Text(content)
    }
}

fn code_body(content: String, filetype: &str) -> EntryBody {
    if content.is_empty() {
        EntryBody::None
    } else {
        EntryBody::Code {
            content,
            filetype: Some(filetype.into()),
        }
    }
}

fn markdown_body(content: String) -> EntryBody {
    if content.is_empty() {
        EntryBody::None
    } else {
        EntryBody::Markdown(content)
    }
}

fn lead(raw: &str) -> (&str, &str) {
    let n = raw.len() - raw.trim_start_matches('\n').len();
    raw.split_at(n)
}

fn user_body(raw: &str, mono: bool) -> EntryBody {
    if raw.trim().is_empty() {
        return EntryBody::None;
    }
    let (lead, body) = lead(raw);
    text_body(format!("{lead}{} {body}", if mono { ">" } else { "›" }))
}

fn reasoning_body(raw: &str, mono: bool) -> EntryBody {
    let clean = raw.replace("[REDACTED]", "");
    if clean.is_empty() {
        return EntryBody::None;
    }
    let (lead, body) = lead(&clean);
    let mark = "Thinking:";
    if let Some(rest) = body.strip_prefix(mark) {
        if mono {
            return text_body(format!("{lead}{mark} {}", rest.trim_start()));
        }
        return code_body(
            format!("{lead}_Thinking:_ {}", rest.trim_start()),
            "markdown",
        );
    }
    if mono {
        text_body(clean.clone())
    } else {
        code_body(clean.clone(), "markdown")
    }
}

fn system_body(raw: &str, phase: Phase) -> EntryBody {
    text_body(if phase == Phase::Progress {
        raw.to_string()
    } else {
        raw.trim().to_string()
    })
}

fn mono_body(body: EntryBody) -> EntryBody {
    match body {
        EntryBody::None | EntryBody::Text(_) | EntryBody::Markdown(_) => body,
        EntryBody::Code { content, .. } => text_body(content),
        EntryBody::Structured(snapshot) => match snapshot {
            // Todo cards are not flattened: the writer draws them with ASCII markers in mono.
            ToolSnapshot::Todo { .. } => EntryBody::Structured(snapshot),
            ToolSnapshot::Code { title, content, .. } => text_body(format!("{title}\n{content}")),
            ToolSnapshot::Diff { items } => text_body(
                items
                    .iter()
                    .map(|i| {
                        let d = i.diff.trim();
                        format!(
                            "{}\n{}",
                            i.title,
                            if d.is_empty() {
                                format!("-{} lines", i.deletions.unwrap_or(0))
                            } else {
                                d.to_string()
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            ToolSnapshot::Task { title, rows, tail } => {
                let mut v = vec![title];
                v.extend(rows);
                v.push(tail);
                text_body(
                    v.into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
            ToolSnapshot::Question { items, tail } => {
                let mut v = vec!["# Questions".to_string()];
                for (q, a) in items {
                    v.push(q);
                    v.push(a);
                }
                v.push(tail);
                text_body(
                    v.into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        },
    }
}

/// `entryFlags(commit)`.
pub fn entry_flags(commit: &StreamCommit) -> EntryFlags {
    let f = |s, t| EntryFlags {
        start_on_new_line: s,
        trailing_newline: t,
    };
    if commit.summary.is_some() {
        return f(true, false);
    }
    match commit.kind {
        EntryKind::User => f(true, false),
        EntryKind::Tool | EntryKind::Assistant | EntryKind::Reasoning => {
            if commit.phase == Phase::Progress {
                f(false, false)
            } else {
                f(true, true)
            }
        }
        EntryKind::Error => f(true, false),
        EntryKind::System => f(true, true),
    }
}

/// `entryDone(commit)`.
pub fn entry_done(commit: &StreamCommit) -> bool {
    match commit.kind {
        EntryKind::Assistant | EntryKind::Reasoning => commit.phase == Phase::Final,
        EntryKind::Tool => {
            commit.phase == Phase::Final
                || (commit.phase == Phase::Progress
                    && commit.tool_state == Some(ToolStateKind::Completed))
        }
        _ => true,
    }
}

/// `entryCanStream(commit, body)`.
pub fn entry_can_stream(commit: &StreamCommit, body: &EntryBody) -> bool {
    if commit.phase != Phase::Progress || matches!(body, EntryBody::None) {
        return false;
    }
    if commit.kind == EntryKind::Tool {
        return commit.tool_state != Some(ToolStateKind::Completed);
    }
    matches!(commit.kind, EntryKind::Assistant | EntryKind::Reasoning)
}

/// `entryBody(commit, options)`.
pub fn entry_body(commit: &StreamCommit, options: BodyOptions) -> EntryBody {
    if commit.summary.is_some() {
        return EntryBody::None;
    }
    let raw = clean_run_text(&commit.text);
    let mono = options.mono;
    if commit.image.is_some() {
        let caption = if raw.trim().is_empty() {
            "Image".to_string()
        } else {
            raw.trim().to_string()
        };
        return if commit.kind == EntryKind::User {
            user_body(&caption, mono)
        } else {
            text_body(mono_tool_text(&caption, mono))
        };
    }
    match commit.kind {
        EntryKind::User => user_body(&raw, mono),
        EntryKind::Tool => {
            let body =
                tool_entry_body(commit, &raw, options.shell_output).unwrap_or(EntryBody::None);
            let result = if mono {
                mono_body(body.clone())
            } else {
                body.clone()
            };
            let EntryBody::Text(content) = &result else {
                return result;
            };
            if !mono || !matches!(body, EntryBody::Text(_)) || commit.phase == Phase::Progress {
                return result;
            }
            text_body(mono_tool_text(content, true))
        }
        EntryKind::Assistant => match commit.phase {
            Phase::Start => EntryBody::None,
            Phase::Final => {
                if commit.interrupted {
                    text_body("assistant interrupted".into())
                } else {
                    EntryBody::None
                }
            }
            Phase::Progress => markdown_body(raw),
        },
        EntryKind::Reasoning => match commit.phase {
            Phase::Start => EntryBody::None,
            Phase::Final => {
                if commit.interrupted {
                    text_body("reasoning interrupted".into())
                } else {
                    EntryBody::None
                }
            }
            Phase::Progress => reasoning_body(&raw, mono),
        },
        _ => {
            let body = system_body(&raw, commit.phase);
            match body {
                EntryBody::Text(c) if mono => text_body(mono_prefix(&c, true)),
                b => b,
            }
        }
    }
}

#[cfg(test)]
mod tests;
