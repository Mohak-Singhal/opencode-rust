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

mod rows;
mod tools;

use rows::collect_entries;
pub use rows::{
    Entry, GroupKind, Node, PartRef, Row, build_rows, build_rows_with, canonical_tool, group_id,
    instruction_paths, is_legacy, reasoning_content,
};
#[cfg(test)]
use tools::{PatchFile, change_counts, script_changes, stopped_shell};
pub use tools::{collapse_shell, collapse_tool_output, tool_output};
use tools::{render_tool, shell_display, str_of};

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

fn md_lines(ctx: &RCtx, text: &str, width: usize, mono: bool) -> Vec<SLine> {
    let o = MdOpts {
        theme: ctx.t(),
        syntax: if mono {
            ctx.thinking_syntax
        } else {
            ctx.syntax
        },
        conceal: ctx.conceal(),
        fg: if mono {
            ctx.t().text.muted
        } else {
            ctx.t().markdown.text
        },
        mono,
        // Assistant text and compaction summaries (`useSessionLinks`); thinking stays plain.
        links: if mono { None } else { ctx.links },
    };
    markdown::render(text, width, &o)
}

pub fn resolve_part<'a>(m: &'a Message, pid: &str) -> Option<&'a Content> {
    if let Some(c) = m
        .content
        .iter()
        .find(|c| matches!(c, Content::Tool(t) if t.id == pid))
    {
        return Some(c);
    }
    let (kind, n) = pid.split_once(':')?;
    let n: usize = n.parse().ok()?;
    m.content
        .iter()
        .filter(|c| match c {
            Content::Text { .. } => kind == "text",
            Content::Reasoning { .. } => kind == "reasoning",
            _ => false,
        })
        .nth(n)
}

fn warn60(ctx: &RCtx) -> Rgba {
    tint(
        ctx.t().background.base,
        ctx.t().text.feedback.warning.base,
        0.6,
    )
}

fn render_part(ctx: &RCtx, r: &PartRef) -> Vec<SLine> {
    let Some(m) = ctx.message(&r.message) else {
        return vec![];
    };
    let Some(part) = resolve_part(m, &r.part) else {
        return vec![];
    };
    match part {
        Content::Text { text, .. } => {
            let t = text.trim();
            if t.is_empty() {
                return vec![];
            }
            md_lines(ctx, t, ctx.width.saturating_sub(3), false)
                .into_iter()
                .map(|l| l.prefixed(&[pad(3)]))
                .collect()
        }
        Content::Reasoning { text, time, .. } => {
            // thinking = "show": header + body with left bars.
            let content = reasoning_content(text);
            if content.is_empty() {
                return vec![];
            }
            let th = ctx.t();
            let done =
                time.as_ref().and_then(|t| t.completed).is_some() || m.time.completed.is_some();
            let bar_c = th.dec(th.background.base);
            let bar = vec![pad(3), s("┃", bar_c), pad(1)];
            let start = time.as_ref().map(|t| t.created).unwrap_or(m.time.created);
            let end = time.as_ref().and_then(|t| t.completed).or(m.time.completed);
            let header = if !done {
                vec![s(format!("{} Thinking", ctx.spinner()), warn60(ctx))]
            } else {
                let d = end
                    .map(|e| locale::duration((e - start).max(0)))
                    .unwrap_or_default();
                vec![s(
                    format!(
                        "Thought{}",
                        if d.is_empty() {
                            String::new()
                        } else {
                            format!(": {d}")
                        }
                    ),
                    warn60(ctx),
                )]
            };
            let mut out = vec![SLine::new(header).prefixed(&bar), SLine::blank()];
            for l in md_lines(ctx, &content, ctx.width.saturating_sub(5), true) {
                out.push(l.prefixed(&bar));
            }
            out
        }
        Content::Tool(t) => {
            let mut out = render_tool(ctx, m, t);
            if ctx.tool_images.get() {
                out.extend(tool_images(ctx, &[t]));
            }
            out
        }
    }
}

/// `inlineToolImages`: the image files of finished tool results, inline (an emptied `data:` URI is a payload the
/// store dropped) or stored as `media:` refs.
pub fn inline_tool_images(t: &ToolPart) -> Vec<String> {
    if t.state.status == "streaming" || t.state.status == "running" {
        return vec![];
    }
    t.state
        .content
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|c| c.kind == "file" && c.mime.as_deref().is_some_and(|m| m.starts_with("image/")))
        .filter_map(|c| c.uri.clone())
        .filter(|u| {
            (u.starts_with("data:image/") && !u.ends_with(','))
                || crate::app::media::media_hash(u).is_some()
        })
        .collect()
}

/// `ToolImages` / `SessionImages` (`paddingLeft 3`, `paddingRight 2`).
fn tool_images(ctx: &RCtx, tools: &[&ToolPart]) -> Vec<SLine> {
    if ctx.image_height == 0 {
        return vec![];
    }
    let uris: Vec<String> = tools.iter().flat_map(|t| inline_tool_images(t)).collect();
    crate::ui::images::session_lines(
        uris,
        ctx.image_height,
        3,
        ctx.width.saturating_sub(5) as u16,
        &[],
        None,
        None,
    )
}

/// The images of a user message (`UserMessage`'s `images`): its image files, deduplicated like
/// `deduplicateVisibleImages`.
pub fn user_images(files: &[FileAttachment]) -> Vec<String> {
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    files
        .iter()
        .filter(|f| {
            let mime = f.mime.as_deref().unwrap_or("");
            let inline = f
                .source
                .as_ref()
                .and_then(|s| s.get("type"))
                .and_then(|t| t.as_str())
                == Some("inline");
            let Some(mention) = f
                .mention
                .as_ref()
                .map(|m| m.text.as_str())
                .filter(|t| mime.starts_with("image/") && inline && !t.is_empty())
            else {
                return true;
            };
            let meta = serde_json::to_string(&(mime, &f.name, &f.description, mention))
                .unwrap_or_default();
            let payload = f.uri.clone().or_else(|| f.data.clone()).unwrap_or_default();
            seen.entry(meta).or_default().insert(payload)
        })
        .filter(|f| f.mime.as_deref().is_some_and(|m| m.starts_with("image/")))
        .map(|f| {
            f.uri.clone().unwrap_or_else(|| {
                format!(
                    "data:{};base64,{}",
                    f.mime.as_deref().unwrap_or(""),
                    f.data.as_deref().unwrap_or("")
                )
            })
        })
        .collect()
}

/// Index of the input message of the turn that contains `idx` (scanning back to the last `idle`).
pub fn turn_bounds(messages: &[Message], idx: usize, legacy: bool) -> Option<usize> {
    let mut input: Option<usize> = None;
    for i in (0..idx).rev() {
        let m = &messages[i];
        if m.kind == "idle" {
            return input;
        }
        if m.kind != "user" && m.kind != "synthetic" {
            continue;
        }
        if legacy {
            return Some(i);
        }
        input = Some(i);
    }
    input
}

pub fn turn_duration(m: &Message, messages: &[Message]) -> i64 {
    let idx = messages.iter().position(|x| x.id == m.id);
    turn_duration_at(m, messages, idx, is_legacy(messages))
}

fn turn_duration_at(m: &Message, messages: &[Message], idx: Option<usize>, legacy: bool) -> i64 {
    let Some(done) = m.time.completed else {
        return 0;
    };
    let idx = idx.unwrap_or(messages.len());
    let start = turn_bounds(messages, idx, legacy)
        .map(|i| messages[i].time.created)
        .unwrap_or(m.time.created);
    (done - start).max(0)
}

pub fn turn_tps(m: &Message, messages: &[Message]) -> Option<f64> {
    let idx = messages.iter().position(|x| x.id == m.id)?;
    turn_tps_at(messages, idx, is_legacy(messages))
}

/// `turnSteps`: the assistant steps of the turn that ends at `idx`.
fn turn_steps(messages: &[Message], idx: usize, legacy: bool) -> Vec<&Message> {
    let end = idx + 1;
    let start = turn_bounds(messages, end, legacy)
        .map(|i| i as isize)
        .unwrap_or(-1);
    messages[((start + 1) as usize)..end]
        .iter()
        .filter(|x| x.kind == "assistant")
        .collect()
}

/// `SessionTurn.tokensPerSecond`: output and reasoning tokens per second while the provider streamed them. Each step
/// counts from its first streamed token (2.3.0) to the end of the response body; steps recorded before
/// `time.firstToken` existed count from request dispatch.
fn turn_tps_at(messages: &[Message], idx: usize, legacy: bool) -> Option<f64> {
    let steps = turn_steps(messages, idx, legacy);
    let durations: Vec<i64> = steps
        .iter()
        .filter_map(|s| {
            s.time
                .streamed
                .map(|st| (st - s.time.first_token.unwrap_or(s.time.created)).max(0))
        })
        .collect();
    if steps.is_empty() || durations.len() != steps.len() {
        return None;
    }
    let out: f64 = steps
        .iter()
        .map(|s| {
            s.tokens
                .as_ref()
                .map(|t| t.output + t.reasoning)
                .unwrap_or(0.0)
        })
        .sum();
    let d: i64 = durations.iter().sum();
    if out <= 0.0 || d <= 0 {
        return None;
    }
    Some(out / (d as f64 / 1000.0))
}

/// Seconds left on a scheduled retry, as the footer shows them (`Retrying in Ns`).
pub fn retry_secs(at: i64, now: i64) -> i64 {
    ((at - now) as f64 / 1000.0).ceil().max(0.0) as i64
}

/// `useLimitNotice`: why a turn stopped at a usage limit or for lack of credits, and how to keep going.
pub struct LimitNotice {
    pub title: String,
    pub body: String,
    pub key: Option<String>,
    pub link: Option<(String, String)>,
}

pub fn limit_notice(ctx: &RCtx, m: &Message, error: &SessionError) -> Option<LimitNotice> {
    use crate::util::usage_limits as ul;
    let reset = ul::refusal_reset(Some(error))
        .or_else(|| ul::retry_reset(Some(error), m.time.completed.unwrap_or(m.time.created)));
    let resets = reset
        .map(|r| format!("Resets {}. ", ul::format_reset_at(r, ctx.now)))
        .unwrap_or_default();
    let model = m.model.clone().unwrap_or_default();
    let name = ctx
        .models
        .iter()
        .find(|x| x.provider_id == model.provider_id && x.id == model.id)
        .map(|x| x.name.clone())
        .unwrap_or_else(|| model.id.clone());
    let key = Some(ctx.models_key.clone());
    match error.kind.as_str() {
        "provider.go-limit" => {
            let title = [
                "OpenCode Go".to_string(),
                ul::go_limit_name(Some(error)).unwrap_or_default(),
                "usage limit reached".into(),
            ]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            Some(LimitNotice {
                title,
                body: format!("{resets}Switch to a free model with"),
                key,
                link: Some((
                    "Or turn on Extra Usage on your Go page to keep going now:".into(),
                    ul::go_limit_link(Some(error)),
                )),
            })
        }
        "provider.model-budget-limit" => Some(LimitNotice {
            title: format!("{name} usage limit reached"),
            body: format!("{resets}Switch model with"),
            key,
            link: None,
        }),
        "provider.budget-limit" => Some(LimitNotice {
            title: "Usage limit reached".into(),
            body: format!("{resets}Paid models are paused. Switch to a free model with"),
            key,
            link: None,
        }),
        _ if error.status == Some(402)
            && ul::served_by_console(ctx.providers.iter().find(|p| p.id == model.provider_id)) =>
        {
            Some(LimitNotice {
                title: format!(
                    "{} is out of credits",
                    ctx.usage
                        .and_then(|u| u.workspace.name.clone())
                        .unwrap_or_else(|| "Your workspace".into())
                ),
                body: "Paid models are paused until an admin adds credits in OpenCode Console."
                    .into(),
                key: None,
                link: None,
            })
        }
        _ => None,
    }
}

/// `UsageLimitNotice`: a box at margin 2 with a left `┃` border in `border.base`, padded 1 left, top and bottom.
pub fn limit_notice_lines(ctx: &RCtx, n: &LimitNotice) -> Vec<SLine> {
    let th = ctx.t();
    let w = ctx.width.saturating_sub(4).max(1);
    let bar = || vec![pad(2), s("┃", th.border), pad(1)];
    let mut out = vec![SLine::new(bar())];
    for l in wrap(&[s(n.title.clone(), th.text.base)], w, Wrap::Word) {
        out.push(SLine::new(l).prefixed(&bar()));
    }
    let mut body = vec![s(n.body.clone(), th.text.muted)];
    if let Some(k) = &n.key {
        body.push(s(" ", th.text.muted));
        body.push(s(k.clone(), th.text.base));
        body.push(s(" to continue.", th.text.muted));
    }
    for l in wrap(&body, w, Wrap::Word) {
        out.push(SLine::new(l).prefixed(&bar()));
    }
    if let Some((label, href)) = &n.link {
        out.push(SLine::new(bar()));
        for l in wrap(&[s(label.clone(), th.text.muted)], w, Wrap::Word) {
            out.push(SLine::new(l).prefixed(&bar()));
        }
        let click = Some(Click::Custom(format!("open-url:{href}")));
        for l in crate::app::integration::wrap_opentui(href, w) {
            out.push(
                SLine::new(vec![s(l, th.text.base)])
                    .prefixed(&bar())
                    .on_click(click.clone()),
            );
        }
    }
    out.push(SLine::new(bar()));
    out
}

fn render_footer(ctx: &RCtx, id: &str) -> Vec<SLine> {
    let Some(m) = ctx.message(id) else {
        return vec![];
    };
    let th = ctx.t();
    let mut out = Vec::new();
    let interrupted = m
        .error
        .as_ref()
        .is_some_and(|e| e.message == "Step interrupted");
    if let Some(e) = &m.error
        && !interrupted
        && m.retry.is_none()
    {
        if e.kind == "provider.free-limit" {
            // `FreeLimitNotice`: two muted lines instead of the error.
            let reset = locale::free_limit_reset(
                e.retry_after_ms,
                m.time.completed.unwrap_or(m.time.created),
                ctx.now,
            );
            let first = format!(
                "You've used today's free messages.{}",
                reset
                    .map(|r| format!(" They reset at {r}."))
                    .unwrap_or_default()
            );
            for l in wrap(
                &[s(first, th.text.muted)],
                ctx.width.saturating_sub(3),
                Wrap::Word,
            ) {
                out.push(SLine::new(l).prefixed(&[pad(3)]));
            }
            let second = [
                s("Upgrade to OpenCode Go → ", th.text.muted),
                s("/connect", th.text.base),
                s(" · Switch model → ", th.text.muted),
                s("/models", th.text.base),
            ];
            for l in wrap(&second, ctx.width.saturating_sub(3), Wrap::Word) {
                out.push(SLine::new(l).prefixed(&[pad(3)]));
            }
        } else if let Some(notice) = limit_notice(ctx, m, e) {
            out.extend(limit_notice_lines(ctx, &notice));
        } else {
            for l in wrap(
                &[s(
                    format!("Error: {}", e.message),
                    th.text.feedback.error.base,
                )],
                ctx.width.saturating_sub(3),
                Wrap::Word,
            ) {
                out.push(SLine::new(l).prefixed(&[pad(3)]));
            }
        }
    }
    if let Some(r) = &m.retry {
        let secs = retry_secs(r.at, ctx.now);
        let head = if secs > 0 {
            format!("Retrying in {secs}s")
        } else {
            "Retry due".into()
        };
        let text = format!("⚠ {head} · attempt {} · {}", r.attempt, r.error.message);
        for l in wrap(
            &[s(text, th.text.feedback.warning.base)],
            ctx.width.saturating_sub(3),
            Wrap::Word,
        ) {
            out.push(SLine::new(l).prefixed(&[pad(3)]));
        }
    }
    if m.retry.is_some() || (m.error.is_some() && !interrupted) {
        out.push(SLine::blank());
    }
    let agent = m.agent.clone().unwrap_or_default();
    let ac = if m.error.is_some() {
        th.text.muted
    } else {
        ctx.agent_color(&agent)
    };
    let mut segs = vec![s(titlecase(&agent), ac)];
    if ctx.term_width >= 28 {
        let model = m.model.as_ref().map(|mr| {
            ctx.models
                .iter()
                .find(|x| x.provider_id == mr.provider_id && x.id == mr.id)
                .map(|x| x.name.clone())
                .unwrap_or_else(|| format!("{}/{}", mr.provider_id, mr.id))
        });
        segs.push(s(
            format!(" · {}", model.unwrap_or_default()),
            th.text.muted,
        ));
    }
    let idx = ctx.position(id);
    let legacy = ctx.legacy();
    let d = turn_duration_at(m, ctx.messages, idx, legacy);
    if d > 0 && (ctx.term_width < 28 || ctx.term_width >= 36) {
        segs.push(s(format!(" · {}", locale::duration(d)), th.text.muted));
    }
    if ctx.config.tps()
        && let Some(v) = idx.and_then(|i| turn_tps_at(ctx.messages, i, legacy))
    {
        segs.push(s(format!(" · {v:.1} tok/s"), th.text.muted));
    }
    // 2.3.1 (#63759) dropped the `· 500ms ttft` segment that 2.3.0 showed here.
    if interrupted {
        segs.push(s(" · interrupted", th.text.muted));
    }
    for l in wrap(&segs, ctx.width.saturating_sub(3), Wrap::Word) {
        out.push(SLine::new(l).prefixed(&[pad(3)]));
    }
    out
}

fn chip(label: &str, name: &str, ctx: &RCtx, light: bool) -> Vec<Seg> {
    let th = ctx.t();
    let lbg = th.accent(if light { 300 } else { 200 });
    vec![
        Seg::new(
            format!(" {label} "),
            Style::default()
                .bg(lbg.tui())
                .fg(th.background.raised.base.tui())
                .add_modifier(Modifier::BOLD),
        ),
        Seg::new(
            format!(" {name} "),
            Style::default()
                .bg(th.dec(th.background.raised.base).tui())
                .fg(th.text.muted.tui()),
        ),
    ]
}

fn rule_line(ctx: &RCtx, center: Vec<Seg>, color: Rgba) -> SLine {
    let cw: usize = center.iter().map(|s| s.width()).sum::<usize>() + 2;
    let total = ctx.width;
    let left = total.saturating_sub(cw) / 2;
    let right = total.saturating_sub(cw + left);
    let mut segs = vec![s("─".repeat(left), color), pad(1)];
    segs.extend(center);
    segs.push(pad(1));
    segs.push(s("─".repeat(right), color));
    SLine::new(segs)
}

fn render_message(ctx: &RCtx, id: &str, light: bool) -> Vec<SLine> {
    let Some(m) = ctx.message(id) else {
        return vec![];
    };
    let th = ctx.t();
    let w = ctx.width;
    match m.kind.as_str() {
        "user" => {
            let files = m.files.clone().unwrap_or_default();
            let skills = m.skills.clone().unwrap_or_default();
            if m.text_str().trim().is_empty() && files.is_empty() && skills.is_empty() {
                return vec![];
            }
            let delivery = ctx.pending_inputs.get(id);
            let bar_c = if delivery.is_some() {
                th.border
            } else {
                ctx.agent_color(ctx.session_agent.unwrap_or("build"))
            };
            let bg = th.background.raised.base.tui();
            let bar = vec![
                Seg::new("┃", Style::default().fg(bar_c.tui()).bg(bg)),
                pad(2),
            ];
            let click = if delivery.map(|d| d.as_str()) == Some("steer") {
                Click::PendingSteer(id.into())
            } else {
                Click::OpenMessage(id.into())
            };
            let mut out = vec![SLine::new(vec![bar[0].clone()])];
            // `paddingLeft` 2 and (2.2.7) `paddingRight` 2 beside the bar.
            for l in wrap(
                &[s(m.text_str(), th.text.base)],
                w.saturating_sub(5).max(1),
                Wrap::Word,
            ) {
                out.push(SLine::new(l).prefixed(&bar));
            }
            let skill_chips: Vec<Vec<Seg>> = skills
                .iter()
                .map(|sk| chip("skill", sk.name.as_deref().unwrap_or(&sk.id), ctx, light))
                .collect();
            let file_chips: Vec<Vec<Seg>> = files
                .iter()
                .map(|f| {
                    let label = if f.mime.as_deref() == Some("application/x-directory") {
                        "dir"
                    } else {
                        "file"
                    };
                    let name = f
                        .name
                        .clone()
                        .or_else(|| f.source_uri())
                        .unwrap_or_else(|| "attachment".into());
                    chip(label, &name, ctx, light)
                })
                .collect();
            // Skills and files are two boxes, each `paddingTop 1`, `gap 1`, `flexWrap "wrap"`.
            for chips in [skill_chips, file_chips] {
                if chips.is_empty() {
                    continue;
                }
                out.push(SLine::new(vec![bar[0].clone()]));
                let mut line: Vec<Seg> = Vec::new();
                let mut used = 0;
                let avail = w.saturating_sub(5);
                for c in chips {
                    let cw: usize = c.iter().map(|x| x.width()).sum();
                    if used > 0 && used + 1 + cw > avail {
                        out.push(SLine::new(std::mem::take(&mut line)).prefixed(&bar));
                        used = 0;
                    }
                    if used > 0 {
                        line.push(pad(1));
                        used += 1;
                    }
                    used += cw;
                    line.extend(c);
                }
                if !line.is_empty() {
                    out.push(SLine::new(line).prefixed(&bar));
                }
            }
            out.push(SLine::new(vec![bar[0].clone()]));
            let out = out
                .into_iter()
                .map(|l| l.with_bg(Some(bg)).on_click(Some(click.clone())));
            // `SessionImages` (`paddingLeft 2` inside the bordered box) above the text.
            let images = if ctx.image_height > 0 {
                user_images(&files)
            } else {
                vec![]
            };
            crate::ui::images::session_lines(
                images,
                ctx.image_height,
                3,
                w.saturating_sub(5) as u16,
                &[bar[0].clone()],
                Some(bg),
                None,
            )
            .into_iter()
            .chain(out)
            .collect()
        }
        "shell" => {
            let error = match m.status.as_deref() {
                Some("killed") => Some("Command cancelled".to_string()),
                Some("timeout") => Some("Command timed out".to_string()),
                _ => m
                    .exit
                    .filter(|e| *e != 0)
                    .map(|e| format!("Command exited with code {e}")),
            };
            let status = if m.status.as_deref() == Some("running") {
                "running"
            } else {
                "completed"
            };
            let output = m.output.as_ref().map(|o| o.output.clone());
            shell_display(
                ctx,
                id,
                None,
                m.shell_id.as_deref(),
                m.command.as_deref(),
                None,
                status,
                false,
                output.as_deref(),
                error,
            )
        }
        "location-switched" => {
            let dir = m
                .location
                .as_ref()
                .map(|l| l.directory.clone())
                .unwrap_or_default();
            vec![SLine::new(clip(
                &[
                    pad(3),
                    s("↳ Moved to ", th.text.muted),
                    s(dir, th.text.feedback.info.base),
                ],
                w,
            ))]
        }
        "agent-switched" => {
            let agent = titlecase(m.agent.as_deref().unwrap_or(""));
            let prev = m.previous.as_ref().and_then(|p| p.as_str());
            let text = match prev {
                Some(p) if Some(p) != m.agent.as_deref() => {
                    format!("Switched agent from {} to {agent}", titlecase(p))
                }
                _ => format!("Switched agent to {agent}"),
            };
            wrap(&[s(text, th.text.muted)], w.saturating_sub(3), Wrap::Word)
                .into_iter()
                .map(|l| SLine::new(l).prefixed(&[pad(3)]))
                .collect()
        }
        "model-switched" => {
            let prev: Option<ModelRef> = m
                .previous
                .as_ref()
                .and_then(|p| serde_json::from_value(p.clone()).ok());
            let text = m
                .model
                .as_ref()
                .map(|mr| switch_label(mr, ctx.models, prev.as_ref()))
                .unwrap_or_default();
            wrap(&[s(text, th.text.muted)], w.saturating_sub(3), Wrap::Word)
                .into_iter()
                .map(|l| SLine::new(l).prefixed(&[pad(3)]))
                .collect()
        }
        "system" | "synthetic" => {
            let meta = if m.kind == "synthetic" {
                m.metadata.clone()
            } else {
                None
            };
            let source = meta
                .as_ref()
                .and_then(|md| str_of(md, "source"))
                .map(|s| s.to_string());
            let text = if m.kind == "system" {
                m.description
                    .clone()
                    .unwrap_or_else(|| "Instructions updated".into())
            } else {
                m.description.clone().unwrap_or_default()
            };
            if matches!(source.as_deref(), Some("subagent") | Some("shell")) {
                let md = meta.unwrap_or(Value::Null);
                let state = str_of(&md, "state").map(|s| s.to_string());
                let actor = if source.as_deref() == Some("shell") {
                    "Shell".to_string()
                } else {
                    titlecase(str_of(&md, "agent").unwrap_or("Subagent"))
                };
                let status = match state.as_deref() {
                    Some("completed") => "finished".to_string(),
                    Some("error") => "failed".to_string(),
                    Some(o) => o.to_string(),
                    None => "finished".to_string(),
                };
                let heading = format!(
                    "{} {actor} {status}",
                    if state.as_deref() == Some("completed") {
                        "↳"
                    } else {
                        "!"
                    }
                );
                let desc = if source.as_deref() == Some("shell") {
                    locale::collapse_ws(&text)
                } else {
                    text
                };
                let suffix = locale::truncate_width(
                    &format!(" · {desc}"),
                    w.saturating_sub(3 + sw(&heading)),
                );
                let color = match state.as_deref() {
                    Some("error") => th.text.feedback.error.base,
                    Some("cancelled") => th.text.feedback.warning.base,
                    _ => th.text.feedback.info.base,
                };
                let child = if source.as_deref() == Some("subagent") {
                    str_of(&md, "childID").map(|s| Click::Navigate(s.to_string()))
                } else {
                    None
                };
                return vec![
                    SLine::new(clip(
                        &[pad(3), s(heading, color), s(suffix, th.text.muted)],
                        w,
                    ))
                    .on_click(child),
                ];
            }
            inline_row(
                ctx,
                if source.as_deref() == Some("goal") {
                    "◎"
                } else {
                    "◈"
                },
                th.text.muted,
                true,
                false,
                false,
                false,
                "Notice",
                vec![s(text, th.text.muted)],
                None,
                None,
                None,
            )
        }
        "skill" => inline_row(
            ctx,
            "→",
            th.text.muted,
            true,
            false,
            false,
            false,
            "Skill",
            vec![s(
                format!("Skill {}", m.name.as_deref().unwrap_or("")),
                th.text.muted,
            )],
            None,
            None,
            None,
        ),
        "compaction" => {
            let status = m.status.as_deref().unwrap_or("running");
            let cancelled =
                status == "failed" && m.error.as_ref().is_some_and(|e| e.kind == "aborted");
            let color = if status == "failed" && !cancelled {
                th.text.feedback.error.base
            } else {
                th.text.muted
            };
            let mut center = Vec::new();
            if status == "running" {
                center.push(s(format!("{} ", ctx.spinner()), color));
            } else if status == "failed" && !cancelled {
                center.push(s("✗ ", color));
            }
            center.push(s(
                if status == "completed"
                    && m.native
                        .as_ref()
                        .is_some_and(|n| n.get("messages").is_some_and(|w| !w.is_null()))
                {
                    "Provider compaction"
                } else {
                    "Compaction"
                },
                color,
            ));
            if cancelled {
                center.push(s(" · cancelled", color));
            }
            if status != "running"
                && let Some(t) = &m.tokens
            {
                let input = t.input + t.cache.read + t.cache.write;
                let output = t.output + t.reasoning;
                if input + output > 0.0 {
                    center.push(s(
                        format!(
                            " · {} in · {} out",
                            locale::number(input),
                            locale::number(output)
                        ),
                        color,
                    ));
                }
            }
            let mut out = vec![rule_line(ctx, center, color)];
            let content = if status == "failed" {
                if cancelled {
                    String::new()
                } else {
                    m.error
                        .as_ref()
                        .map(|e| e.message.clone())
                        .unwrap_or_default()
                }
            } else {
                m.summary.clone().unwrap_or_default()
            };
            let content = content.trim();
            if !content.is_empty() {
                out.push(SLine::blank());
                out.extend(
                    md_lines(ctx, content, w.saturating_sub(3), false)
                        .into_iter()
                        .map(|l| l.prefixed(&[pad(3)])),
                );
            }
            out
        }
        "idle" => match &m.error {
            Some(e) => wrap(
                &[s(
                    format!("Error: {}", e.message),
                    th.text.feedback.error.base,
                )],
                w.saturating_sub(3),
                Wrap::Word,
            )
            .into_iter()
            .map(|l| SLine::new(l).prefixed(&[pad(3)]))
            .collect(),
            None => vec![],
        },
        _ => vec![],
    }
}

fn group_lines(
    ctx: &RCtx,
    kind: GroupKind,
    children: &[Node],
    completed: bool,
    pending: &[PartRef],
    level: usize,
    light: bool,
) -> Vec<SLine> {
    let th = ctx.t();
    let id = group_id(kind, children, level);
    let verbosity = ctx.config.verbosity();
    let default_open =
        verbosity == "high" && matches!(kind, GroupKind::Exploration | GroupKind::Instructions);
    let expanded = ctx.is_expanded(&id, default_open);
    let mut entries = Vec::new();
    collect_entries(children, &mut entries);
    let is_pending = |e: &Entry| matches!(e, Entry::Part(r) if pending.iter().any(|p| p == r));
    let click = Some(Click::ToggleGroup(id.clone()));
    let mut out = Vec::new();
    let render_children = |mode: &str| -> Vec<SLine> {
        let mut v = Vec::new();
        let (outside, tool_images) = (ctx.images_outside.get(), ctx.tool_images.get());
        for n in children {
            match n {
                Node::Group {
                    kind: k,
                    children: c,
                    ..
                } => {
                    ctx.images_outside.set(outside || mode == "tool");
                    ctx.tool_images.set(true);
                    v.extend(group_lines(ctx, *k, c, true, &[], level + 1, light));
                    ctx.images_outside.set(outside);
                    ctx.tool_images.set(tool_images);
                }
                Node::Entry(e) => {
                    if is_pending(e) {
                        continue;
                    }
                    ctx.tool_images.set(mode != "tool");
                    if mode == "thought" {
                        if let Entry::Part(r) = e
                            && let Some(m) = ctx.message(&r.message)
                            && let Some(Content::Reasoning { text, .. }) = resolve_part(m, &r.part)
                        {
                            let content = reasoning_content(text);
                            if content.is_empty() {
                                continue;
                            }
                            v.push(SLine::blank());
                            let bar =
                                vec![pad(3), s("┃", th.dec(th.background.raised.base)), pad(1)];
                            for l in md_lines(ctx, &content, ctx.width.saturating_sub(5), true) {
                                v.push(l.prefixed(&bar));
                            }
                        }
                    } else {
                        v.extend(render_entry(ctx, e, light));
                    }
                    ctx.tool_images.set(tool_images);
                }
            }
        }
        v
    };
    match kind {
        GroupKind::Reasoning => {
            let thoughts: Vec<(&Message, &Content)> = entries
                .iter()
                .filter(|e| !is_pending(e))
                .filter_map(|e| match e {
                    Entry::Part(r) => {
                        let m = ctx.message(&r.message)?;
                        let p = resolve_part(m, &r.part)?;
                        match p {
                            Content::Reasoning { text, .. }
                                if !reasoning_content(text).is_empty() =>
                            {
                                Some((m, p))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect();
            if thoughts.is_empty() {
                return out;
            }
            if ctx.config.thinking() != "hide" {
                // Not grouped: each part renders individually, separated by row gaps.
                let mut first = true;
                for e in &entries {
                    let lines = render_entry(ctx, e, light);
                    if lines.is_empty() {
                        continue;
                    }
                    if !first {
                        out.push(SLine::blank());
                    }
                    first = false;
                    out.extend(lines);
                }
                return out;
            }
            // Latest title.
            let mut latest: Option<String> = None;
            for (m, p) in &thoughts {
                if let Content::Reasoning { text, time, .. } = p {
                    match reasoning_title(&reasoning_content(text)) {
                        Some(t) => latest = Some(t),
                        None => {
                            if time.as_ref().and_then(|t| t.completed).is_some()
                                || m.time.completed.is_some()
                            {
                                latest = None;
                            }
                        }
                    }
                }
            }
            let duration: i64 = thoughts
                .iter()
                .map(|(_, p)| match p {
                    Content::Reasoning { time: Some(t), .. } => {
                        t.completed.map(|c| (c - t.created).max(0)).unwrap_or(0)
                    }
                    _ => 0,
                })
                .sum();
            let color = if !completed {
                th.text.base
            } else if expanded {
                th.text.feedback.warning.base
            } else {
                warn60(ctx)
            };
            let pending_label = latest
                .as_ref()
                .map(|l| format!("Thinking: {l}"))
                .unwrap_or_else(|| "Thinking".into());
            let mut label = if completed {
                "Thought".to_string()
            } else {
                pending_label.clone()
            };
            if completed
                && !expanded
                && let Some(l) = &latest
            {
                label.push_str(&format!(": {l}"));
            }
            if completed && thoughts.len() > 1 {
                label.push_str(&format!(" · {} steps", thoughts.len()));
            }
            if completed && duration > 0 {
                label.push_str(&format!(" · {}", locale::duration(duration)));
            }
            // opencode-rs: the busy status line says "Thinking…" (with the title) while a thought is in progress, so the
            // collapsed live row is not drawn too; it appears as "Thought · <duration>" once the thought completes.
            if !completed && !expanded {
                return out;
            }
            out.extend(inline_row(
                ctx,
                if expanded { "-" } else { "+" },
                color,
                completed,
                false,
                false,
                !completed,
                &pending_label,
                vec![s(label, color)],
                None,
                None,
                click,
            ));
            if expanded {
                out.extend(render_children("thought"));
            }
        }
        GroupKind::Exploration => {
            let tools: Vec<&ToolPart> = entries
                .iter()
                .filter(|e| !is_pending(e))
                .filter_map(|e| match e {
                    Entry::Part(r) => match resolve_part(ctx.message(&r.message)?, &r.part)? {
                        Content::Tool(t) => Some(t),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            if ctx.config.grouping() == "none" {
                let mut first = true;
                for e in &entries {
                    let lines = render_entry(ctx, e, light);
                    if lines.is_empty() {
                        continue;
                    }
                    if !first {
                        out.push(SLine::blank());
                    }
                    first = false;
                    out.extend(lines);
                }
                return out;
            }
            let done = completed
                || (!tools.is_empty() && tools.iter().all(|t| t.time.completed.is_some()));
            if !tools.is_empty() {
                let mut counts: Vec<(String, usize)> = Vec::new();
                for t in &tools {
                    let n = canonical_tool(&t.name);
                    let name = match n {
                        "grep" | "glob" | "websearch" => "search",
                        "webfetch" => "fetch",
                        o => o,
                    }
                    .to_string();
                    match counts.iter_mut().find(|(k, _)| *k == name) {
                        Some((_, c)) => *c += 1,
                        None => counts.push((name, 1)),
                    }
                }
                let names: Vec<String> = counts
                    .iter()
                    .map(|(n, c)| {
                        let plural = if *c == 1 {
                            n.clone()
                        } else if n == "search" || n == "fetch" {
                            format!("{n}es")
                        } else {
                            format!("{n}s")
                        };
                        format!("{c} {plural}")
                    })
                    .collect();
                let label = format!(
                    "{}: {}",
                    if done { "Explored" } else { "Exploring" },
                    names.join(", ")
                );
                out.extend(inline_row(
                    ctx,
                    if done { "→" } else { "✱" },
                    th.text.muted,
                    done,
                    false,
                    false,
                    !done,
                    &label,
                    vec![s(label.clone(), th.text.muted)],
                    None,
                    None,
                    click,
                ));
                if expanded {
                    out.extend(render_children("tool"));
                }
            }
            if !ctx.images_outside.get() {
                out.extend(tool_images(ctx, &tools));
            }
        }
        GroupKind::Instructions => {
            let mut files: HashSet<String> = HashSet::new();
            for e in &entries {
                if let Entry::Message(id) = e
                    && let Some(m) = ctx.message(id)
                {
                    files.extend(instruction_paths(m));
                }
            }
            let n = files.len();
            out.extend(inline_row(
                ctx,
                "◈",
                th.text.muted,
                true,
                false,
                false,
                false,
                "",
                vec![s(
                    format!(
                        "Instructions: {n} {}",
                        if n == 1 { "file" } else { "files" }
                    ),
                    th.text.muted,
                )],
                None,
                None,
                click,
            ));
            if expanded {
                out.extend(render_children("normal"));
            }
        }
        GroupKind::Activity => {
            let (label, active) = activity_summary(ctx, &entries, pending, completed);
            if !label.is_empty() {
                out.extend(inline_row(
                    ctx,
                    if expanded { "−" } else { "+" },
                    th.text.muted,
                    true,
                    false,
                    false,
                    !expanded && active,
                    &label,
                    vec![s(label.clone(), th.text.muted)],
                    None,
                    None,
                    click,
                ));
                if expanded {
                    let mut first = true;
                    for n in children {
                        let lines = match n {
                            Node::Group {
                                kind: k,
                                children: c,
                                ..
                            } => group_lines(ctx, *k, c, true, &[], level + 1, light),
                            Node::Entry(e) if !is_pending(e) => render_entry(ctx, e, light),
                            _ => vec![],
                        };
                        if lines.is_empty() {
                            continue;
                        }
                        out.push(SLine::blank());
                        let _ = first;
                        first = false;
                        out.extend(lines);
                    }
                }
            }
        }
    }
    // Permission-blocked tools stay visible below the collapsed header.
    if level == 0 {
        for r in pending {
            if entries
                .iter()
                .any(|e| matches!(e, Entry::Part(x) if x == r))
            {
                out.extend(render_part(ctx, r));
            }
        }
    }
    out
}

pub fn reasoning_title(text: &str) -> Option<String> {
    let re = regex::Regex::new(r"^\*\*([^*\n]+)\*\*(?:\r?\n\r?\n|$)").unwrap();
    re.captures(text.trim()).map(|c| c[1].trim().to_string())
}

fn activity_summary(
    ctx: &RCtx,
    entries: &[&Entry],
    pending: &[PartRef],
    closed: bool,
) -> (String, bool) {
    let mut counts = [0usize; 6]; // command, edit, thought, read, tool, instruction
    let mut files: HashSet<String> = HashSet::new();
    let mut active_label: Option<String> = None;
    let mut active = false;
    for e in entries {
        match e {
            Entry::Message(id) => {
                if let Some(m) = ctx.message(id) {
                    files.extend(instruction_paths(m));
                }
            }
            Entry::Part(r) => {
                if pending.iter().any(|p| p == r) {
                    continue;
                }
                let Some(m) = ctx.message(&r.message) else {
                    continue;
                };
                let Some(p) = resolve_part(m, &r.part) else {
                    continue;
                };
                match p {
                    Content::Reasoning { text, time, .. } => {
                        let is_active = !closed
                            && time.as_ref().and_then(|t| t.completed).is_none()
                            && m.time.completed.is_none();
                        if is_active {
                            // opencode-rs: no "Thinking…" label of its own; the busy status line shows it.
                            active = true;
                        } else if !reasoning_content(text).is_empty() {
                            counts[2] += 1;
                        }
                    }
                    Content::Tool(t) => {
                        let st = t.state.status.as_str();
                        let is_active = st == "streaming" || st == "running";
                        let name = canonical_tool(&t.name);
                        if is_active {
                            active = true;
                            let noun = match name {
                                "shell" => "command",
                                "execute" => "code",
                                o => o,
                            };
                            active_label.get_or_insert(format!(
                                "{} {noun}…",
                                if st == "streaming" {
                                    "Preparing"
                                } else {
                                    "Running"
                                }
                            ));
                        }
                        if name == "execute" {
                            let calls: Vec<&Value> = if st == "streaming" {
                                vec![]
                            } else {
                                t.state
                                    .metadata
                                    .as_ref()
                                    .and_then(|m| m.get("toolCalls"))
                                    .and_then(|c| c.as_array())
                                    .map(|a| {
                                        a.iter()
                                            .filter(|c| {
                                                matches!(
                                                    str_of(c, "status"),
                                                    Some("completed") | Some("error")
                                                )
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            };
                            for c in &calls {
                                if canonical_tool(str_of(c, "tool").unwrap_or("")) == "read" {
                                    counts[3] += 1;
                                } else {
                                    counts[4] += 1;
                                }
                            }
                            if calls.is_empty() && !is_active {
                                counts[4] += 1;
                            }
                            continue;
                        }
                        if is_active {
                            continue;
                        }
                        match name {
                            "shell" => counts[0] += 1,
                            "read" => counts[3] += 1,
                            "edit" | "write" | "patch" => counts[1] += 1,
                            _ => counts[4] += 1,
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    counts[5] = files.len();
    let names = ["command", "edit", "thought", "read", "tool", "instruction"];
    let label: Vec<String> = counts
        .iter()
        .zip(names)
        .filter(|(c, _)| **c > 0)
        .map(|(c, n)| format!("{c} {n}{}", if *c == 1 { "" } else { "s" }))
        .collect();
    let label = label.join(", ");
    (
        if label.is_empty() {
            active_label.unwrap_or_default()
        } else {
            label
        },
        active,
    )
}

fn render_turn_usage(ctx: &RCtx, ids: &[String]) -> Vec<SLine> {
    let th = ctx.t();
    let steps: Vec<&Message> = ids.iter().filter_map(|id| ctx.message(id)).collect();
    let Some(last) = steps.last() else {
        return vec![];
    };
    let t = last.tokens.clone().unwrap_or_default();
    let new = t.input + t.cache.write;
    let total = t.total();
    let text = format!(
        "{} step{} · latest: {} new · {} cached · {} total",
        steps.len(),
        if steps.len() == 1 { "" } else { "s" },
        locale::grouped(new as i64),
        locale::grouped(t.cache.read as i64),
        locale::grouped(total as i64)
    );
    vec![SLine::new(vec![
        pad(3),
        s("+ ", th.text.muted),
        Seg::new("Tokens", bold(fg(th.text.muted))),
        s(format!(": {text}"), th.text.muted),
    ])]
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
