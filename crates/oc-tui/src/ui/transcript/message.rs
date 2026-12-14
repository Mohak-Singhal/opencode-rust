//! Rendering of a whole message, its chips and rules, and the assistant footer.

use super::parts::{md_lines, user_images};
use super::tools::{shell_display, str_of};
use super::turns::{limit_notice, limit_notice_lines, retry_secs, turn_duration_at, turn_tps_at};
use super::{RCtx, inline_row, pad, s, switch_label};
use crate::api::types::ModelRef;
use crate::theme::color::Rgba;
use crate::ui::text::{Click, SLine, Seg, Wrap, clip, wrap};
use crate::util::locale;
use crate::util::locale::{titlecase, width as sw};
use ratatui::style::{Modifier, Style};
use serde_json::Value;

pub(super) fn render_footer(ctx: &RCtx, id: &str) -> Vec<SLine> {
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

pub(super) fn rule_line(ctx: &RCtx, center: Vec<Seg>, color: Rgba) -> SLine {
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

pub(super) fn render_message(ctx: &RCtx, id: &str, light: bool) -> Vec<SLine> {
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
