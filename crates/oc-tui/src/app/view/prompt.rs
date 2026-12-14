//! Prompt box text: muted state, highlight color, wrapped prompt lines, and the placeholder.

use super::{pad, s};
use crate::app::App;
use crate::theme::{Rgba, Theme};
use crate::ui::prompt::ChipKind;
use crate::ui::text::{SLine, Seg, fg};
use crate::util::locale;
use ratatui::style::Style;

impl App {
    /// The prompt reads as muted while a leader key is pending or a side pane has the focus.
    pub(in crate::app) fn prompt_muted(&self) -> bool {
        !self.pending_keys.is_empty() || (self.right_focus && self.session_id().is_some())
    }

    pub(in crate::app) fn highlight(&self, t: &Theme) -> Rgba {
        if self.prompt_muted() {
            return t.border;
        }
        if self.editor.shell {
            return t.text.action.primary.selected;
        }
        self.current_agent()
            .map(|a| self.agent_color(&a.id))
            .unwrap_or(t.border)
    }

    /// Prompt box lines (bar, textarea, metadata, cap, footer) and cursor offset.
    pub(in crate::app) fn prompt_lines(
        &self,
        t: &Theme,
        width: usize,
    ) -> (Vec<SLine>, Option<(u16, u16)>) {
        let term_w = self.size.0 as usize;
        let term_h = self.size.1 as usize;
        let prompt_bg = t.dec(t.background.raised.base);
        let bg = prompt_bg.tui();
        let hl = self.highlight(t);
        let padx = if term_w < 44 { 1 } else { 2 };
        let inner = width.saturating_sub(1 + padx * 2).max(1);
        let muted = self.prompt_muted();
        let text_c = if muted { t.text.muted } else { t.text.base };
        // The border sits on the outer box, which has no background: the page shows behind the bar.
        let bar = Seg::new(
            "┃",
            Style::default()
                .fg(hl.tui())
                .bg(t.background.base.tui_or_reset()),
        );
        let mut out = Vec::new();
        out.push(SLine::new(vec![bar.clone()]).with_bg(Some(bg)));
        // `prompt.image_preview`: the attached images above the input, then one blank row.
        if let Some(strip) = self.prompt_strip(inner as u16) {
            let mut strip = (*strip).clone();
            for b in &mut strip.boxes {
                b.0 += (1 + padx) as u16;
            }
            if let Some(m) = &mut strip.more {
                m.0 += (1 + padx) as u16;
            }
            let strip = std::sync::Arc::new(strip);
            for row in 0..strip.height {
                let mut l = SLine::new(vec![bar.clone()]).with_bg(Some(bg));
                l.image = Some(crate::ui::images::ImageRow {
                    strip: strip.clone(),
                    row,
                });
                out.push(l);
            }
            out.push(SLine::new(vec![bar.clone()]).with_bg(Some(bg)));
        }
        let top = out.len() as u16;
        let max_h = 6.max(term_h / 3);
        let syntax = &self.syntax;
        let chip_style = |k: ChipKind| -> Style {
            let scope = match k {
                ChipKind::File => "extmark.file",
                ChipKind::Agent => "extmark.agent",
                ChipKind::Skill => "extmark.skill",
                ChipKind::Paste => "extmark.paste",
            };
            crate::ui::highlight::token_style(syntax.get(scope))
        };
        let mut cursor = None;
        if self.editor.is_empty() {
            let ph = self.placeholder_text(width);
            let line = vec![bar.clone(), pad(padx), s(ph, t.text.muted)];
            out.push(SLine::new(line).with_bg(Some(bg)));
            cursor = Some(((1 + padx) as u16, top));
        } else {
            let rows = self.editor.render(inner, fg(text_c), &chip_style);
            let (crow, ccol) = self.editor.cursor_pos(inner);
            let start = (crow + 1)
                .saturating_sub(max_h)
                .min(rows.len().saturating_sub(1));
            for (i, r) in rows.iter().enumerate().skip(start).take(max_h) {
                let mut segs = vec![bar.clone(), pad(padx)];
                segs.extend(r.iter().cloned());
                out.push(SLine::new(segs).with_bg(Some(bg)));
                if i == crow {
                    cursor = Some((
                        (1 + padx + ccol.min(inner)) as u16,
                        top + (i - start) as u16,
                    ));
                }
            }
        }
        out.push(SLine::new(vec![bar.clone()]).with_bg(Some(bg)));
        // Metadata row.
        let mut meta = vec![bar.clone(), pad(padx)];
        meta.extend(self.metadata_segs(t, hl, muted));
        out.push(SLine::new(meta).with_bg(Some(bg)));
        // Cap row: `╹` + `▀` in promptBg.
        let cap = vec![
            s("╹", hl),
            s("▀".repeat(width.saturating_sub(1)), prompt_bg),
        ];
        out.push(SLine::new(cap));
        // Footer row.
        out.push(self.prompt_footer(t, width));
        (out, cursor)
    }

    fn placeholder_text(&self, width: usize) -> String {
        if self.session_id().is_some() {
            return String::new();
        }
        let w = self.size.0 as usize;
        let normal = [
            "Fix a TODO in the codebase",
            "What is the tech stack of this project?",
            "Fix broken tests",
        ];
        let shell = ["ls -la", "git status", "pwd"];
        let text = if self.editor.shell {
            format!(
                "Run a command… \"{}\"",
                shell[self.placeholder % shell.len()]
            )
        } else {
            format!(
                "Ask anything… \"{}\"",
                normal[self.placeholder % normal.len()]
            )
        };
        let tw = if w < 44 {
            w.saturating_sub(5)
        } else {
            75.min(w.saturating_sub(4)).saturating_sub(5)
        }
        .max(1);
        let _ = width;
        locale::take_width(&text, tw).trim_end().to_string()
    }
}
