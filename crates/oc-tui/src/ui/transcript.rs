//! Session transcript: row model (`rows.ts`, `grouping/*`) and rendering of every message,
//! part, tool, group and footer kind (`routes/session/index.tsx`, `group-view.tsx`).

use super::diff;
use super::highlight::{filetype, highlight};
use super::markdown::{self, MdOpts};
use super::text::*;
use crate::api::types::*;
use crate::config::Config;
use crate::theme::{Rgba, SyntaxStyle, Theme, tint};
use crate::util::locale::{self, titlecase, width as sw};
use ratatui::style::{Modifier, Style};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod groups;
mod message;
mod parts;
mod rows;
mod tools;
mod turns;

pub use groups::reasoning_title;
use groups::{group_lines, render_turn_usage};
use message::{render_footer, render_message, rule_line};
pub use parts::{inline_tool_images, resolve_part, user_images};
use parts::{md_lines, render_part, tool_images, warn60};
use rows::collect_entries;
pub use rows::{
    Entry, GroupKind, Node, PartRef, Row, build_rows, build_rows_with, canonical_tool, group_id,
    instruction_paths, is_legacy, reasoning_content,
};
#[cfg(test)]
use tools::{PatchFile, change_counts, script_changes, stopped_shell};
pub use tools::{collapse_shell, collapse_tool_output, tool_output};
use tools::{render_tool, shell_display, str_of};
pub use turns::{
    LimitNotice, limit_notice, limit_notice_lines, retry_secs, turn_bounds, turn_duration, turn_tps,
};
use turns::{turn_duration_at, turn_tps_at};

/// Everything a row renderer needs.
pub struct RCtx<'a> {
    pub theme: &'a Theme,
    pub syntax: &'a SyntaxStyle,
    pub thinking_syntax: &'a SyntaxStyle,
    pub config: &'a Config,
    /// Content width (`ctx.width`).
    pub width: usize,
    pub term_width: usize,
    pub models: &'a [ModelInfo],
    pub messages: &'a [Message],
    pub session_agent: Option<&'a str>,
    pub agent_colors: &'a HashMap<String, Rgba>,
    pub default_agent_color: Rgba,
    pub expanded: &'a HashMap<String, bool>,
    pub permission_tool: Option<&'a str>,
    pub pending_inputs: &'a HashMap<String, String>,
    pub now: i64,
    pub animations: bool,
    pub redo_key: String,
    pub running_shells: &'a HashSet<String>,
    pub shell_output: &'a HashMap<String, String>,
    pub running_sessions: &'a HashSet<String>,
    pub home: Option<String>,
    /// Optional `message id → index in messages` map (first occurrence); without it lookups scan.
    pub index: Option<&'a HashMap<String, usize>>,
    /// Precomputed [`is_legacy`] of `messages`.
    pub legacy: Option<bool>,
    /// The location's providers (which models OpenCode Console serves).
    pub providers: &'a [ProviderInfo],
    /// The location's OpenCode Console usage limits, once loaded and signed in.
    pub usage: Option<&'a crate::util::usage_limits::Info>,
    /// First shortcut of `model.list`, or `/models` (the usage-limit notices' key).
    pub models_key: String,
    /// Session links in assistant text and compaction summaries.
    pub links: Option<&'a crate::ui::markdown::SessionLinks<'a>>,
    /// Rows of a transcript image strip (`session.image_preview`), 0 when previews are off.
    pub image_height: u16,
    /// `ToolPart`'s `images` prop: false for the tools listed inside an expanded exploration group.
    pub tool_images: std::cell::Cell<bool>,
    /// `Group`'s `imagesOutside`: the group's tool images are shown by an enclosing group.
    pub images_outside: std::cell::Cell<bool>,
}

impl RCtx<'_> {
    fn t(&self) -> &Theme {
        self.theme
    }
    fn agent_color(&self, agent: &str) -> Rgba {
        self.agent_colors
            .get(agent)
            .copied()
            .unwrap_or(self.default_agent_color)
    }
    fn message(&self, id: &str) -> Option<&Message> {
        self.position(id).map(|i| &self.messages[i])
    }
    fn position(&self, id: &str) -> Option<usize> {
        if let Some(i) = self.index.and_then(|ix| ix.get(id)).copied()
            && self.messages.get(i).is_some_and(|m| m.id == id)
        {
            return Some(i);
        }
        self.messages.iter().position(|m| m.id == id)
    }
    fn legacy(&self) -> bool {
        self.legacy.unwrap_or_else(|| is_legacy(self.messages))
    }
    fn is_expanded(&self, id: &str, default: bool) -> bool {
        self.expanded.get(id).copied().unwrap_or(default)
    }
    fn spinner(&self) -> String {
        if self.animations {
            SPINNER_GLYPH.to_string()
        } else {
            "⋯".into()
        }
    }
    fn conceal(&self) -> bool {
        self.config.markdown_mode() == "rendered"
    }
    fn path(&self, p: &str) -> String {
        format_path(p, self.home.as_deref())
    }
    fn split_view(&self) -> bool {
        match self.config.diffs_view() {
            "unified" => false,
            "split" => true,
            _ => self.width > 120,
        }
    }
}

/// `usePathFormatter().format`: relative paths stay; home-prefixed paths become `~/…`.
pub fn format_path(p: &str, cwd: Option<&str>) -> String {
    if let Some(cwd) = cwd
        && let Some(rest) = p.strip_prefix(&format!("{cwd}/"))
    {
        return rest.to_string();
    }
    locale::abbreviate_home(p)
}

fn s(text: impl Into<String>, c: Rgba) -> Seg {
    Seg::new(text, fg(c))
}

fn pad(n: usize) -> Seg {
    Seg::new(" ".repeat(n), Style::default())
}

/// Inline tool row (`InlineToolRow`): icon column (2) at paddingLeft 3.
#[allow(clippy::too_many_arguments)]
fn inline_row(
    ctx: &RCtx,
    icon: &str,
    color: Rgba,
    complete: bool,
    failed: bool,
    denied: bool,
    spinner: bool,
    pending: &str,
    label: Vec<Seg>,
    status: Option<Seg>,
    error: Option<(&str, bool)>,
    click: Option<Click>,
) -> Vec<SLine> {
    let w = ctx.width;
    let err_c = ctx.t().text.feedback.error.base;
    let mut style = fg(if failed { err_c } else { color });
    if denied {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    let mut out = Vec::new();
    let mut head: Vec<Seg>;
    if spinner {
        head = vec![Seg::new(format!("{} ", ctx.spinner()), fg(color))];
        head.extend(
            label
                .into_iter()
                .map(|s| Seg::new(s.text, s.style.fg(color.tui()))),
        );
    } else if complete || failed {
        head = vec![Seg::new(format!("{icon:<2}"), style)];
        head.extend(label.into_iter().map(|s| {
            let mut st = s.style.fg(if failed { err_c.tui() } else { color.tui() });
            if denied {
                st = st.add_modifier(Modifier::CROSSED_OUT);
            }
            Seg::new(s.text, st)
        }));
    } else {
        head = vec![Seg::new(format!("{} {pending}", ctx.spinner()), fg(color))];
    }
    if let Some(st) = status {
        head.push(Seg::new(" ", Style::default()));
        head.push(st);
    }
    let lines = wrap(&head, w.saturating_sub(3).max(1), Wrap::Word);
    for (i, l) in lines.into_iter().enumerate() {
        let prefix = if i == 0 { vec![pad(3)] } else { vec![pad(5)] };
        out.push(SLine::new(l).prefixed(&prefix).on_click(click.clone()));
    }
    if let Some((msg, true)) = error
        && failed
    {
        for l in wrap(&[s(msg, err_c)], w.saturating_sub(5).max(1), Wrap::Word) {
            out.push(SLine::new(l).prefixed(&[pad(5)]).on_click(click.clone()));
        }
    }
    out
}

/// `BlockTool`: left bar in `background.base` over a raised panel, `paddingLeft` and (2.2.7) `paddingRight` 2.
fn block(
    ctx: &RCtx,
    header: Vec<Seg>,
    body: Vec<SLine>,
    error: Option<(String, Rgba)>,
    click: Option<Click>,
) -> Vec<SLine> {
    let t = ctx.t();
    let bg = t.background.raised.base.tui();
    let bar = vec![
        Seg::new("┃", Style::default().fg(t.background.base.tui()).bg(bg)),
        pad(2),
    ];
    let inner = block_inner(ctx);
    let mut out = vec![SLine::new(vec![bar[0].clone()]).with_bg(Some(bg))];
    let mut sections: Vec<Vec<SLine>> = Vec::new();
    if !header.is_empty() {
        sections.push(
            wrap(&header, inner, Wrap::Word)
                .into_iter()
                .map(SLine::new)
                .collect(),
        );
    }
    if !body.is_empty() {
        sections.push(body);
    }
    if let Some((e, c)) = error {
        sections.push(
            wrap(&[s(e, c)], inner, Wrap::Word)
                .into_iter()
                .map(SLine::new)
                .collect(),
        );
    }
    for (i, sec) in sections.into_iter().enumerate() {
        if i > 0 {
            out.push(SLine::new(vec![bar[0].clone()]).with_bg(Some(bg)));
        }
        for l in sec {
            let lbg = l.bg;
            let mut line = l.prefixed(&bar).with_bg(Some(bg));
            if let Some(b) = lbg {
                // Keep inner line backgrounds (diff rows) for their own cells.
                for seg in line.segs.iter_mut().skip(2) {
                    if seg.style.bg.is_none() {
                        seg.style = seg.style.bg(b);
                    }
                }
                let used = line.width();
                if used < ctx.width {
                    line.segs.push(Seg::new(
                        " ".repeat(ctx.width - used),
                        Style::default().bg(b),
                    ));
                }
            }
            out.push(line);
        }
    }
    out.push(SLine::new(vec![bar[0].clone()]).with_bg(Some(bg)));
    for l in out.iter_mut() {
        l.click = click.clone();
    }
    out
}

/// The content width of a `BlockTool`: its bar, `paddingLeft` 2 and `paddingRight` 2.
fn block_inner(ctx: &RCtx) -> usize {
    ctx.width.saturating_sub(5).max(1)
}

fn path_header(ctx: &RCtx, label: &str, path: &str, color: Rgba, spinner: bool) -> Vec<Seg> {
    let label = if spinner {
        format!("{} {}", ctx.spinner(), label.trim_start_matches("# "))
    } else {
        label.to_string()
    };
    let max = ctx
        .width
        .saturating_sub(6 + sw(&label) + if spinner { 2 } else { 0 })
        .max(2);
    vec![
        s(label, color),
        s(" ", color),
        s(locale::truncate_file_path(path, max), color),
    ]
}

fn titlecase_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn subagent_model_label(value: &str, models: &[ModelInfo]) -> String {
    let (reference, variant) = match value.split_once('#') {
        Some((r, v)) => (r, Some(v)),
        None => (value, None),
    };
    let (provider, model) = match reference.split_once('/') {
        Some((p, m)) => (p, m),
        None => ("", reference),
    };
    let name = models
        .iter()
        .find(|m| m.provider_id == provider && m.id == model)
        .map(|m| m.name.clone());
    format!(
        "{}{}",
        name.unwrap_or_else(|| reference.to_string()),
        variant.map(|v| format!(" ({v})")).unwrap_or_default()
    )
}

/// `switchLabel` (`src/util/model.ts`).
pub fn switch_label(model: &ModelRef, models: &[ModelInfo], previous: Option<&ModelRef>) -> String {
    if let Some(p) = previous
        && p.provider_id == model.provider_id
        && p.id == model.id
    {
        return format!(
            "Switched variant to {}",
            model.variant.as_deref().unwrap_or("default")
        );
    }
    let display = models
        .iter()
        .find(|m| m.provider_id == model.provider_id && m.id == model.id)
        .map(|m| m.name.clone());
    match display {
        None => {
            let parts: Vec<&str> = [
                Some(model.provider_id.as_str()),
                Some(model.id.as_str()),
                model.variant.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect();
            format!("Switched model to {}", parts.join("/"))
        }
        Some(d) => {
            let v = model
                .variant
                .as_deref()
                .filter(|v| *v != "default")
                .map(|v| format!(" ({v})"))
                .unwrap_or_default();
            format!("Switched model to {d}{v}")
        }
    }
}

pub fn render_entry(ctx: &RCtx, e: &Entry, light: bool) -> Vec<SLine> {
    match e {
        Entry::Message(id) => render_message(ctx, id, light),
        Entry::Part(r) => render_part(ctx, r),
        Entry::Footer(id) => render_footer(ctx, id),
        Entry::CompactionQueued(_) => {
            let th = ctx.t();
            vec![rule_line(
                ctx,
                vec![s("◇ Compaction queued", th.text.muted)],
                th.border,
            )]
        }
        Entry::TurnUsage(ids) => render_turn_usage(ctx, ids),
    }
}

pub fn render_row(ctx: &RCtx, row: &Row, light: bool) -> Vec<SLine> {
    match row {
        Row::Entry(e) => render_entry(ctx, e, light),
        Row::Group {
            kind,
            children,
            completed,
            pending,
        } => group_lines(ctx, *kind, children, *completed, pending, 0, light),
    }
}

/// Revert banner (`RevertMessage`).
pub fn revert_banner(ctx: &RCtx, count: usize, files: &[FileDiff]) -> Vec<SLine> {
    let th = ctx.t();
    let bg = th.background.raised.base.tui();
    // The border sits on the outer box, which has no background: the page shows behind the bar.
    let bar = vec![
        Seg::new(
            "┃",
            Style::default()
                .fg(th.background.raised.base.tui())
                .bg(th.background.base.tui_or_reset()),
        ),
        pad(2),
    ];
    let mut out = vec![SLine::new(vec![bar[0].clone()])];
    out.push(
        SLine::new(vec![s(
            format!(
                "{count} message{} reverted",
                if count == 1 { "" } else { "s" }
            ),
            th.text.muted,
        )])
        .prefixed(&bar),
    );
    if !files.is_empty() {
        out.push(SLine::new(vec![bar[0].clone()]));
        for f in files {
            let label = match f.status.as_deref() {
                Some("added") => "A",
                Some("deleted") => "D",
                _ => "M",
            };
            let extra = if f.additions > 0 {
                sw(&format!("+{}", f.additions)) + 1
            } else {
                0
            } + if f.deletions > 0 {
                sw(&format!("-{}", f.deletions)) + 1
            } else {
                0
            };
            let mut segs = vec![
                s(label, th.text.muted),
                pad(1),
                s(
                    locale::truncate_file_path(&f.file, ctx.width.saturating_sub(7 + extra).max(2)),
                    th.text.base,
                ),
            ];
            if f.additions > 0 {
                segs.push(s(format!(" +{}", f.additions), th.diff.text_added));
            }
            if f.deletions > 0 {
                segs.push(s(format!(" -{}", f.deletions), th.diff.text_removed));
            }
            out.push(SLine::new(segs).prefixed(&bar));
        }
        out.push(SLine::new(vec![bar[0].clone()]));
    }
    out.push(
        SLine::new(vec![
            s(&ctx.redo_key, th.text.base),
            s(" or /redo to restore", th.text.muted),
        ])
        .prefixed(&bar),
    );
    out.push(SLine::new(vec![bar[0].clone()]));
    out.into_iter()
        .map(|l| l.with_bg(Some(bg)).on_click(Some(Click::RevertClear)))
        .collect()
}

#[cfg(test)]
mod tests;
