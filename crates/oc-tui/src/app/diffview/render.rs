//! Drawing the diff viewer frame and its footer.

use super::{DiffLayout, needs_base, source_label};
use crate::app::App;
use crate::theme::{Rgba, Theme};
use crate::ui::text::{Click, Seg, Wrap, bold, clip, fg, fill, put, put_segs, seg, wrap};
use crate::util::locale::width as sw;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

impl App {
    /// The full-screen route on the home screen.
    pub fn draw_diff(&mut self, buf: &mut Buffer, area: Rect, t: &Theme) {
        let l = DiffLayout {
            width: area.width,
            docked: false,
            focused: true,
            panel: false,
        };
        self.draw_diff_in(buf, area, t, l);
    }

    /// One viewer in `area` with layout `l` (`DiffViewerContent`).
    pub fn draw_diff_in(&mut self, buf: &mut Buffer, area: Rect, t: &Theme, l: DiffLayout) {
        let surface = l.surface(t);
        fill(buf, area, surface.tui());
        let Some(d) = self.diff.clone() else { return };
        if let Some(dv) = self.diff.as_mut() {
            dv.layout = l;
        }
        let compact = l.compact();
        let tree = self.diff_tree_shown(&l);
        let footer_h: u16 = if compact {
            if l.docked { 3 } else { 1 }
        } else {
            0
        };
        let mut y = area.y;
        let mut h = area.height.saturating_sub(footer_h);
        if !tree {
            let top = if l.docked { 1 } else { 0 };
            let header_h = top + 1;
            let x = area.x + 2;
            let right = area.right().saturating_sub(if compact { 1 } else { 2 });
            let count = format!(
                "{}/{}",
                d.files
                    .iter()
                    .filter(|f| d.reviewed.contains(&f.file))
                    .count(),
                d.files.len()
            );
            let mut segs = vec![Seg::new(
                source_label(&d.mode).0,
                bold(fg(t.text.action.secondary.base)),
            )];
            if let Some(detail) = self.diff_detail() {
                segs.push(seg(format!(" · {detail}"), fg(t.text.muted)));
            }
            let w = right.saturating_sub(x) as usize;
            let room = w.saturating_sub(sw(&count) + 1);
            put_segs(buf, x, area.y + top, &clip(&segs, room), room);
            put(
                buf,
                right.saturating_sub(sw(&count) as u16),
                area.y + top,
                &count,
                fg(t.text.muted),
                sw(&count),
            );
            self.hits.push((
                Rect::new(x, area.y + top, room as u16, 1),
                Click::Custom("diff.switch_source".into()),
            ));
            y += header_h;
            h = h.saturating_sub(header_h);
        }
        let content = Rect::new(area.x, y, area.width, h);
        let message = if d.loading {
            Some(("Loading diff…".to_string(), t.text.muted))
        } else if d.error {
            let text = if d.base.is_none() && needs_base(&d.mode) {
                "Could not load diff. Choose a base branch from Diff source, or select Uncommitted."
            } else {
                "Could not load diff. Reopen the diff viewer to try again."
            };
            Some((text.to_string(), t.text.feedback.error.base))
        } else if d.mode == "committed" && d.base.is_none() && d.base_loaded {
            Some(("Committed comparison unavailable without base metadata. Choose a base branch from Diff source.".to_string(), t.text.muted))
        } else if d.files.is_empty() {
            Some(("No changes to show".to_string(), t.text.muted))
        } else {
            None
        };
        if let Some((m, c)) = message {
            let top = if compact { 1 } else { 2 };
            let lines = wrap(
                &[seg(m, fg(c))],
                content.width.saturating_sub(4) as usize,
                Wrap::Word,
            );
            for (i, line) in lines.into_iter().enumerate() {
                let yy = content.y + top + i as u16;
                if yy >= content.bottom() {
                    break;
                }
                put_segs(
                    buf,
                    content.x + 2,
                    yy,
                    &line,
                    content.width.saturating_sub(4) as usize,
                );
            }
        } else {
            let mut pane = content;
            if tree {
                let tw = Self::diff_tree_width(&l);
                self.draw_diff_tree(
                    buf,
                    Rect::new(content.x, content.y, tw, content.height),
                    t,
                    &d,
                );
                pane = Rect::new(
                    content.x + tw,
                    content.y,
                    content.width - tw,
                    content.height,
                );
            }
            self.draw_diff_patches(buf, pane, t, &d, &l, surface);
        }
        if compact {
            self.draw_diff_footer(
                buf,
                Rect::new(
                    area.x,
                    area.bottom().saturating_sub(footer_h),
                    area.width,
                    footer_h,
                ),
                t,
                &l,
                surface,
            );
        } else if !tree {
            let help = self.keybinds.shortcut("diff.help");
            if !help.is_empty() {
                put(
                    buf,
                    area.right().saturating_sub(1),
                    area.y,
                    "?",
                    fg(t.text.base),
                    1,
                );
                self.hits.push((
                    Rect::new(area.right().saturating_sub(1), area.y, 1, 1),
                    Click::Custom("diff.help".into()),
                ));
            }
        }
    }

    /// The compact footer: `<key> focus prompt` (docked) or `<key> close`, and `? see all`; dimmed
    /// while the docked panel is not focused.
    fn draw_diff_footer(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
        l: &DiffLayout,
        surface: Rgba,
    ) {
        if area.height == 0 {
            return;
        }
        fill(buf, area, t.background.base.tui());
        let mut y = area.y;
        if l.docked {
            put(
                buf,
                area.x,
                y,
                &"▀".repeat(area.width as usize),
                Style::default()
                    .fg(surface.tui())
                    .bg(t.background.base.tui()),
                area.width as usize,
            );
            y += 1;
        }
        let focused = !l.docked || l.focused;
        let dim = |s: Style| s.add_modifier(Modifier::DIM);
        let key_style = if focused {
            fg(t.background.action.primary.focused)
        } else {
            dim(fg(t.text.action.primary.disabled))
        };
        let label_style = if focused { fg(t.text.muted) } else { key_style };
        let help_style = if focused {
            fg(t.text.base)
        } else {
            dim(fg(t.text.action.primary.disabled))
        };
        let help_label = if focused {
            fg(t.text.muted)
        } else {
            help_style
        };
        let bg = t.background.base.tui();
        let key = self.keybinds.shortcut(if l.docked {
            "pane.focus.left"
        } else {
            "diff.close"
        });
        let label = if l.docked { " focus prompt" } else { " close" };
        let help = self.keybinds.shortcut("diff.help");
        let right: Vec<Seg> = if help.is_empty() {
            vec![]
        } else {
            vec![
                Seg::new(help, help_style.bg(bg)),
                Seg::new(" see all", help_label.bg(bg)),
            ]
        };
        let rw: usize = right.iter().map(|s| s.width()).sum();
        let x = area.x + 2;
        let room = (area.width as usize).saturating_sub(2 + 1 + rw);
        let left = vec![
            Seg::new(key, key_style.bg(bg)),
            Seg::new(label, label_style.bg(bg)),
        ];
        put_segs(buf, x, y, &clip(&left, room), room);
        put_segs(
            buf,
            area.right().saturating_sub(1 + rw as u16),
            y,
            &right,
            rw,
        );
        self.hits.push((
            Rect::new(x, y, room as u16, 1),
            Click::Custom(if l.docked {
                "diff.focus".into()
            } else {
                "diff.close".into()
            }),
        ));
        if rw > 0 {
            self.hits.push((
                Rect::new(area.right().saturating_sub(1 + rw as u16), y, rw as u16, 1),
                Click::Custom("diff.help".into()),
            ));
        }
    }
}
