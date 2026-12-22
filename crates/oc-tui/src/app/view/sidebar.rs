//! The session sidebar.

use super::s;
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{SLine, Seg, Wrap, bold, draw_lines, fg, fill, put, wrap};
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

impl App {
    pub(super) fn draw_sidebar(&mut self, buf: &mut Buffer, area: Rect, t: &Theme, sid: &str) {
        let bg = t.background.raised.base.tui();
        fill(buf, area, bg);
        let inner = Rect::new(
            area.x + 2,
            area.y + 1,
            area.width.saturating_sub(4),
            area.height.saturating_sub(2),
        );
        let w = inner.width as usize;
        let mut lines: Vec<SLine> = Vec::new();
        let title = self
            .store
            .session(sid)
            .map(|s| s.display_title())
            .unwrap_or_default();
        for l in wrap(
            &[Seg::new(title, bold(fg(t.text.base)))],
            w.saturating_sub(2).max(1),
            Wrap::Word,
        ) {
            lines.push(SLine::new(l));
        }
        lines.push(SLine::blank());
        // Context block.
        let has_usage = self.usage_data().is_some();
        if let Some(s0) = self.store.session(sid)
            && (has_usage || s0.cost > 0.0)
            && self.builtin_active("opencode.sidebar.context")
        {
            lines.push(SLine::new(vec![Seg::new("Context", bold(fg(t.text.base)))]));
            let last = self.store.messages(sid).iter().rev().find(|m| {
                m.kind == "assistant" && m.tokens.as_ref().is_some_and(|t| t.total() > 0.0)
            });
            if let Some(m) = last {
                let tokens = m
                    .tokens
                    .as_ref()
                    .expect("find() required tokens to be Some")
                    .total();
                lines.push(SLine::new(vec![s(
                    format!("{} tokens", locale::grouped(tokens as i64)),
                    t.text.muted,
                )]));
                let mr = m.model.clone().unwrap_or_default();
                if let Some(c) = self
                    .models_ref()
                    .iter()
                    .find(|x| x.provider_id == mr.provider_id && x.id == mr.id)
                    .map(|x| x.limit.context)
                    .filter(|c| *c > 0.0)
                {
                    lines.push(SLine::new(vec![s(
                        format!("{}% used", ((tokens / c) * 100.0).round() as i64),
                        t.text.muted,
                    )]));
                }
                if let Some(tok) = m.tokens.as_ref()
                    && (tok.cache.read > 0.0 || tok.cache.write > 0.0)
                    && let Some(pct) =
                        locale::cache_hit_percent(tok.input, tok.cache.read, tok.cache.write)
                {
                    let label = if tok.cache.read == 0.0 && tok.cache.write > 0.0 {
                        "cold start · 0% cached".to_string()
                    } else {
                        format!("{} cached", locale::format_percent(pct))
                    };
                    lines.push(SLine::new(vec![s(label, t.text.muted)]));
                }
            }
            if s0.cost > 0.0 {
                lines.push(SLine::new(vec![s(
                    format!("{} spent", locale::usd(s0.cost)),
                    t.text.muted,
                )]));
            }
            lines.push(SLine::blank());
        }
        // Limit block (the `opencode.sidebar.limit` built-in): what the usage limits leave for the selected model.
        lines.extend(self.sidebar_limit_lines(t));
        // MCP block.
        let servers = self.loc().and_then(|l| l.mcp.clone()).unwrap_or_default();
        if !servers.is_empty() && self.builtin_active("opencode.sidebar.mcp") {
            lines.push(SLine::new(vec![Seg::new("MCP", bold(fg(t.text.base)))]));
            for sv in &servers {
                let (c, label) = match sv.status.status.as_str() {
                    "connected" => (t.text.feedback.success.base, "Connected"),
                    "pending" => (t.text.muted, "Connecting"),
                    "failed" => (t.text.feedback.error.base, "Error"),
                    "disabled" => (t.text.muted, "Disabled"),
                    "needs_auth" => (t.text.feedback.warning.base, "Sign in"),
                    _ => (t.text.muted, sv.status.status.as_str()),
                };
                let lc = if sv.status.status == "failed" {
                    t.text.feedback.error.base
                } else {
                    t.text.muted
                };
                lines.push(SLine::new(vec![
                    s("• ", c),
                    Seg::new(
                        locale::truncate_width(&sv.name, w.saturating_sub(sw(label) + 3)),
                        bold(fg(t.text.base)),
                    ),
                    s(format!(" {label}"), lc),
                ]));
            }
        }
        // Todo block (the `opencode.sidebar.todo` built-in), after MCP.
        if self.builtin_active(super::super::sidebar_todo::ID) {
            self.sidebar_todo(&mut lines, t, sid, w.saturating_sub(1));
        }
        let hits = draw_lines(buf, inner, &lines, 0, "");
        self.hits.extend(hits);
        // Footer: location (the `opencode.sidebar.footer` built-in).
        if !self.builtin_active("opencode.sidebar.footer") {
            return;
        }
        let dir = self.location_dir();
        let branch = self
            .loc()
            .and_then(|l| l.vcs.as_ref())
            .and_then(|v| v.pointer("/branch/current"))
            .and_then(|b| b.as_str())
            .map(|b| b.to_string());
        let label = format!(
            "{}{}",
            locale::abbreviate_home(&dir),
            branch.map(|b| format!(":{b}")).unwrap_or_default()
        );
        let y = inner.bottom().saturating_sub(1);
        put(
            buf,
            inner.x,
            y,
            &locale::truncate_file_path(&label, 38.min(w)),
            fg(t.text.muted).bg(bg),
            w,
        );
        // The getting-started card sits a row above the location.
        if self.onboarding_visible() {
            let card = self.onboarding_lines(w);
            let h = card.len() as u16;
            let top = y.saturating_sub(1 + h).max(inner.y);
            let hits = draw_lines(
                buf,
                Rect::new(
                    inner.x,
                    top,
                    inner.width,
                    y.saturating_sub(1).saturating_sub(top),
                ),
                &card,
                0,
                "",
            );
            self.hits.extend(hits);
        }
    }
}
