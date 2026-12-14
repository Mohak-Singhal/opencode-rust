//! Drawing the file tree.

use super::{DiffViewer, FILE_TREE_STATUS_WIDTH, source_label, tree_rows, truncate_chain};
use crate::app::App;
use crate::theme::{Theme, tint};
use crate::ui::text::{Click, Seg, bold, clip, fg, fill, put, put_segs, seg};
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

impl App {
    pub(super) fn draw_diff_tree(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
        d: &DiffViewer,
    ) {
        let bg = t.background.raised.base;
        fill(buf, area, bg.tui());
        // Top edge row, then the box with padding 2 left/right and 1 at the bottom.
        let inner = Rect::new(
            area.x + 2,
            area.y + 1,
            area.width.saturating_sub(4),
            area.height.saturating_sub(2),
        );
        let (label, _) = source_label(&d.mode);
        let count = format!(
            "{}/{}",
            d.files
                .iter()
                .filter(|f| d.reviewed.contains(&f.file))
                .count(),
            d.files.len()
        );
        let mut segs = vec![Seg::new(
            label,
            bold(fg(t.text.action.secondary.base)).bg(bg.tui()),
        )];
        if let Some(detail) = self.diff_detail() {
            segs.push(seg(format!(" · {detail}"), fg(t.text.muted).bg(bg.tui())));
        }
        let w = inner.width as usize;
        put_segs(
            buf,
            inner.x,
            inner.y,
            &clip(&segs, w.saturating_sub(sw(&count) + 1)),
            w,
        );
        put(
            buf,
            inner.right().saturating_sub(sw(&count) as u16),
            inner.y,
            &count,
            fg(t.text.muted).bg(bg.tui()),
            sw(&count),
        );
        self.hits.push((
            Rect::new(
                inner.x,
                inner.y,
                inner.width.saturating_sub(sw(&count) as u16 + 1),
                1,
            ),
            Click::Custom("diff.switch_source".into()),
        ));
        let rows = tree_rows(&d.files);
        let faint = tint(t.text.muted, bg, 0.45);
        let rail = tint(t.text.muted, bg, 0.7);
        let content_w = w.saturating_sub(FILE_TREE_STATUS_WIDTH + 1);
        // Rows from below the header's bottom margin to above the footer (help + its padding).
        let help = self.keybinds.shortcut("diff.help");
        let footer_h = if help.is_empty() { 0 } else { 3 };
        let list_h = inner.height.saturating_sub(2 + footer_h) as usize;
        let selected = d.selected.or_else(|| {
            if self.diff_single() {
                self.visible_files().first().copied()
            } else {
                None
            }
        });
        let selected_row = selected
            .and_then(|s| rows.iter().position(|r| r.file == Some(s)))
            .unwrap_or(0);
        let start = selected_row.saturating_sub(list_h.saturating_sub(1));
        for (i, r) in rows.iter().enumerate().skip(start).take(list_h) {
            let y = inner.y + 2 + (i - start) as u16;
            let indent = "│ ".repeat(r.depth.min(content_w.saturating_sub(3) / 2));
            let marker = if r.file.is_some() { "≡ " } else { "▾ " };
            let reviewed = r
                .file
                .and_then(|f| d.files.get(f))
                .is_some_and(|f| d.reviewed.contains(&f.file));
            let is_selected = r.file.is_some() && r.file == selected;
            let fgc = if r.file.is_none() {
                t.text.muted
            } else if is_selected {
                t.text.action.primary.selected
            } else if reviewed {
                t.text.muted
            } else {
                t.text.base
            };
            let nw = content_w.saturating_sub(sw(&indent) + sw(marker));
            let name = if r.file.is_none() {
                truncate_chain(&r.name, nw)
            } else {
                locale::truncate_file_path(&r.name, nw)
            };
            let mut st = fg(fgc).bg(bg.tui());
            if is_selected {
                st = st.add_modifier(Modifier::BOLD);
            }
            let mut x = inner.x;
            x += put(buf, x, y, &indent, fg(rail).bg(bg.tui()), w) as u16;
            x += put(buf, x, y, marker, fg(faint).bg(bg.tui()), w) as u16;
            put(buf, x, y, &name, st, nw);
            if let Some(fi) = r.file {
                let status = if reviewed {
                    "✓"
                } else {
                    match d.files[fi].status.as_deref() {
                        Some("modified") => "M",
                        Some("added") => "A",
                        Some("deleted") => "D",
                        _ => "?",
                    }
                };
                let sc = if reviewed {
                    t.text.muted
                } else {
                    match d.files[fi].status.as_deref() {
                        Some("added") => t.diff.text_added,
                        Some("deleted") => t.diff.text_removed,
                        _ => t.text.muted,
                    }
                };
                put(
                    buf,
                    inner.right().saturating_sub(FILE_TREE_STATUS_WIDTH as u16),
                    y,
                    status,
                    fg(sc).bg(bg.tui()),
                    1,
                );
                self.hits.push((
                    Rect::new(inner.x, y, inner.width, 1),
                    Click::Custom(format!("diff.file:{fi}")),
                ));
            }
        }
        // Footer: the help shortcut with a blank row above and below it.
        if !help.is_empty() {
            let y = inner.bottom().saturating_sub(2);
            let x = inner.x + put(buf, inner.x, y, &help, fg(t.text.base).bg(bg.tui()), w) as u16;
            put(buf, x, y, " help", fg(t.text.muted).bg(bg.tui()), w);
            self.hits.push((
                Rect::new(inner.x, y, (sw(&help) + 5) as u16, 1),
                Click::Custom("diff.help".into()),
            ));
        }
    }
}
