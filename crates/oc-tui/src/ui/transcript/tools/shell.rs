//! Shell tool display: command, output, and status lines.

use super::collapse::collapse_shell;
use super::tool_error;
use crate::api::types::ToolPart;
use crate::ui::text::{Click, SLine, Seg, Wrap, wrap};
use crate::ui::transcript::{RCtx, block, block_inner, pad, s};
use crate::util::locale;
use ratatui::style::Style;

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::transcript) fn shell_display(
    ctx: &RCtx,
    key: &str,
    part: Option<&ToolPart>,
    shell_id: Option<&str>,
    command: Option<&str>,
    workdir: Option<&str>,
    status: &str,
    background: bool,
    output: Option<&str>,
    error: Option<String>,
) -> Vec<SLine> {
    let t = ctx.t();
    let permission = part.is_some_and(|p| ctx.permission_tool == Some(p.id.as_str()));
    let color = if permission {
        t.text.feedback.warning.base
    } else {
        t.text.base
    };
    let bg_running = shell_id.is_some_and(|id| ctx.running_shells.contains(id));
    let running = status == "running" || bg_running;
    let expanded = ctx.is_expanded(&format!("shell:{key}"), false);
    let out_text = if status == "streaming" {
        String::new()
    } else if let Some(id) = shell_id {
        if background && !expanded {
            String::new()
        } else if status == "completed" && output.is_some() {
            locale::strip_ansi(output.unwrap_or("").trim())
        } else {
            locale::strip_ansi(
                ctx.shell_output
                    .get(id)
                    .map(|s| s.as_str())
                    .or(output)
                    .unwrap_or("")
                    .trim(),
            )
        }
    } else {
        locale::strip_ansi(output.unwrap_or("").trim())
    };
    let max_lines = 10;
    let max_chars =
        max_lines * 20usize.max(ctx.width.saturating_sub(8 + if running { 2 } else { 0 }));
    let wd = workdir.map(|w| ctx.path(w));
    let prefix = match wd.as_deref() {
        Some(w) if !w.is_empty() && w != "." => format!("cd {w} && "),
        _ => String::new(),
    };
    let input = command
        .map(|c| format!("{}{prefix}{c}", if running { "" } else { "$ " }))
        .unwrap_or_default();
    let (ci, co, overflow) = collapse_shell(&input, &out_text, max_lines, max_chars);
    let (li, lo) = if expanded {
        (input.clone(), out_text.clone())
    } else {
        (ci, co)
    };
    let inner = block_inner(ctx);
    let mut body: Vec<SLine> = Vec::new();
    match command {
        None => {
            let txt = if running || status == "streaming" {
                format!("{} Writing command…", ctx.spinner())
            } else {
                "Writing command…".into()
            };
            body.push(SLine::new(vec![s(
                txt,
                if running { color } else { t.text.muted },
            )]));
        }
        Some(_) => {
            let mode = if expanded { Wrap::Word } else { Wrap::Char };
            if running {
                let mut lines = wrap(&[s(&li, color)], inner.saturating_sub(2).max(1), mode);
                if !expanded {
                    lines.truncate(2);
                }
                for (i, l) in lines.into_iter().enumerate() {
                    let p = if i == 0 {
                        vec![s(format!("{} ", ctx.spinner()), color)]
                    } else {
                        vec![pad(2)]
                    };
                    body.push(SLine::new(l).prefixed(&p));
                }
            } else {
                let mut lines = wrap(&[s(&li, t.text.base)], inner, mode);
                if !expanded {
                    lines.truncate(2);
                }
                body.extend(lines.into_iter().map(SLine::new));
            }
            if !lo.is_empty() {
                body.push(SLine::blank());
                body.extend(
                    wrap(&[s(&lo, t.text.muted)], inner, Wrap::Word)
                        .into_iter()
                        .map(SLine::new),
                );
            }
        }
    }
    if background {
        body.push(SLine::blank());
        body.push(SLine::new(vec![Seg::new(
            " Background ",
            Style::default()
                .bg(t.dec(t.background.raised.base).tui())
                .fg(t.text.muted.tui()),
        )]));
    }
    let expandable = shell_id.is_some() || overflow;
    let click = if expandable {
        Some(Click::ToggleTool(format!("shell:{key}")))
    } else {
        None
    };
    let err = error
        .or_else(|| part.and_then(tool_error))
        .map(|e| (e, t.text.feedback.error.base));
    block(ctx, vec![], body, err, click)
}
