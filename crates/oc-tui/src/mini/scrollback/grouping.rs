//! Entry grouping, separator rows and entry look (color and attributes) for scrollback commits.

use crate::mini::cell::{Color, attr};
use crate::mini::entry_body::{BodyOptions, entry_body};
use crate::mini::theme::{EntryTheme, MiniSyntax, RunTheme};
use crate::mini::tool::{EntryBody, tool_structured_final};
use crate::mini::types::*;

/// `entryGroupKey(commit)`.
pub fn entry_group_key(c: &StreamCommit) -> Option<String> {
    let part = c.part_id.as_ref()?;
    let key = format!("{}\u{0}{}", c.message_id.as_deref().unwrap_or(""), part);
    if tool_structured_final(c) {
        return Some(format!("tool:{key}:final"));
    }
    let kind = match c.kind {
        EntryKind::System => "system",
        EntryKind::User => "user",
        EntryKind::Assistant => "assistant",
        EntryKind::Reasoning => "reasoning",
        EntryKind::Tool => "tool",
        EntryKind::Error => "error",
    };
    Some(format!("{kind}:{key}"))
}

/// `sameEntryGroup(left, right)`.
pub fn same_entry_group(left: Option<&StreamCommit>, right: &StreamCommit) -> bool {
    let Some(left) = left else { return false };
    match (entry_group_key(left), entry_group_key(right)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn entry_layout_block(c: &StreamCommit, body: &EntryBody) -> bool {
    if c.image.is_some() {
        return true;
    }
    if c.kind == EntryKind::Tool {
        if matches!(body, EntryBody::Structured(_) | EntryBody::Markdown(_)) {
            return true;
        }
        if c.phase == Phase::Progress
            && c.tool_state == Some(ToolStateKind::Completed)
            && let EntryBody::Text(t) = body
            && t.contains('\n')
        {
            return true;
        }
        return false;
    }
    true
}

/// `separatorRows(prev, next, body)`.
pub fn separator_rows(prev: Option<&StreamCommit>, next: &StreamCommit, body: &EntryBody) -> usize {
    let Some(p) = prev else { return 0 };
    if same_entry_group(Some(p), next) {
        return 0;
    }
    let prev_body = entry_body(p, BodyOptions::default());
    if !entry_layout_block(p, &prev_body) && !entry_layout_block(next, body) {
        return 0;
    }
    1
}

fn entry_failed(c: &StreamCommit) -> bool {
    c.kind == EntryKind::Tool
        && (c.tool_state == Some(ToolStateKind::Error)
            || c.part
                .as_ref()
                .is_some_and(|p| p.status == ToolStatus::Error))
}

/// `entryLook(commit, theme)`: `(fg, attrs)`.
pub fn entry_look(c: &StreamCommit, t: &EntryTheme) -> (Color, u8) {
    if c.kind == EntryKind::User {
        return (t.user.body, 0);
    }
    if entry_failed(c) {
        return (t.error.body, attr::BOLD);
    }
    if c.phase == Phase::Final {
        return (t.system.body, 0);
    }
    if c.kind == EntryKind::Tool && c.phase == Phase::Start {
        return (t.tool.start.unwrap_or(t.tool.body), 0);
    }
    match c.kind {
        EntryKind::Assistant => (t.assistant.body, 0),
        EntryKind::Reasoning => (t.reasoning.body, 0),
        EntryKind::Error => (t.error.body, attr::BOLD),
        EntryKind::Tool => (t.tool.body, 0),
        _ => (t.system.body, 0),
    }
}

/// `entryColor(commit, theme)`.
pub fn entry_color(c: &StreamCommit, t: &RunTheme) -> Color {
    match c.kind {
        EntryKind::Assistant => t.entry.assistant.body,
        EntryKind::Reasoning => t.entry.reasoning.body,
        _ if entry_failed(c) => t.entry.error.body,
        EntryKind::Tool => t.block.text,
        _ => entry_look(c, &t.entry).0,
    }
}

/// Empty syntax used when the theme has none (`RUN_THEME_FALLBACK` / mono).
pub(super) fn syntax_of(t: &RunTheme) -> MiniSyntax {
    t.block.syntax.clone().unwrap_or_default()
}
