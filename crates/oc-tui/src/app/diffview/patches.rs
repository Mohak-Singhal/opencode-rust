//! Drawing the patch list and building diff lines (unified and split).

use super::{DiffLayout, DiffViewer, is_image};
use crate::app::App;
use crate::theme::{Rgba, Theme};
use crate::ui::text::{Click, SLine, Seg, Wrap, clip, draw_lines, fg, fill, seg, wrap};
use crate::util::locale;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

impl App {
    /// The patch column: the fixed top edge, then the cards.
    pub(super) fn draw_diff_patches(
        &mut self,
        buf: &mut Buffer,
        pane: Rect,
        t: &Theme,
        d: &DiffViewer,
        l: &DiffLayout,
        surface: Rgba,
    ) {
        if pane.height == 0 {
            return;
        }
        let inset = l.inset();
        let view = Rect::new(
            pane.x,
            pane.y + 1,
            pane.width,
            pane.height.saturating_sub(1),
        );
        let (lines, starts, hunks, headers) =
            self.diff_lines(t, d, pane.width as usize, l, surface);
        let total = lines.len();
        let scroll = d.scroll.min(total.saturating_sub(view.height as usize));
        if let Some(dv) = self.diff.as_mut() {
            dv.total = total;
            dv.viewport = view.height as usize;
            dv.file_starts = starts.clone();
            dv.hunk_starts = hunks;
            dv.scroll = scroll;
        }
        // The fixed edge belongs to the card at the top of the view.
        let top_card = starts
            .iter()
            .rev()
            .find(|(_, s)| *s <= scroll)
            .map(|(f, _)| *f);
        let edge = match top_card.and_then(|f| d.files.get(f)) {
            Some(f) if d.reviewed.contains(&f.file) => t.background.raised.high,
            _ => t.diff.bg_context,
        };
        fill(
            buf,
            Rect::new(
                pane.x + inset,
                pane.y,
                pane.width.saturating_sub(inset * 2),
                1,
            ),
            edge.tui(),
        );
        draw_lines(buf, view, &lines, scroll, "");
        // The header of the card containing the top line sticks to the top, bounded by its card.
        if let Some((fi, start)) = starts.iter().rev().find(|(_, s)| *s <= scroll).copied()
            && scroll > start
            && let Some((h0, h1)) = headers
                .iter()
                .find(|(f, _, _)| *f == fi)
                .map(|(_, a, b)| (a.clone(), b.clone()))
        {
            let end = starts
                .iter()
                .find(|(_, s)| *s > start)
                .map(|(_, s)| s.saturating_sub(1))
                .unwrap_or(total);
            if scroll + 2 <= end {
                draw_lines(
                    buf,
                    Rect::new(view.x, view.y, view.width, 2),
                    &[h0, h1],
                    0,
                    "",
                );
            }
        }
    }

    /// Rows of the patch column (full width, insets included) plus file starts, hunk starts and
    /// each file's header rows.
    #[allow(clippy::type_complexity)]
    fn diff_lines(
        &self,
        t: &Theme,
        d: &DiffViewer,
        width: usize,
        l: &DiffLayout,
        surface: Rgba,
    ) -> (
        Vec<SLine>,
        Vec<(usize, usize)>,
        Vec<usize>,
        Vec<(usize, SLine, SLine)>,
    ) {
        let compact = l.compact();
        let inset = l.inset() as usize;
        let cw = width.saturating_sub(inset * 2);
        let mut out = Vec::new();
        let mut starts = Vec::new();
        let mut hunks = Vec::new();
        let mut headers = Vec::new();
        let split = self.diff_view_split(l);
        let base = t.background.base.tui();
        let side = |text: &str| {
            Seg::new(
                text.repeat(inset),
                Style::default().fg(surface.tui()).bg(base),
            )
        };
        // A card row: surface insets around the card's cells.
        let row = |segs: Vec<Seg>, card: Rgba| -> SLine {
            let mut v = vec![Seg::new(
                " ".repeat(inset),
                Style::default().bg(surface.tui()),
            )];
            let clipped = clip(&segs, cw);
            let used: usize = clipped.iter().map(|s| s.width()).sum();
            v.extend(clipped.into_iter().map(|s| {
                if s.style.bg.is_none() {
                    Seg::new(s.text, s.style.bg(card.tui()))
                } else {
                    s
                }
            }));
            v.push(Seg::new(
                " ".repeat(cw.saturating_sub(used)),
                Style::default().bg(card.tui()),
            ));
            v.push(Seg::new(
                " ".repeat(inset),
                Style::default().bg(surface.tui()),
            ));
            SLine::new(v)
        };
        // `CardGap`: a half row of base background, the card's color over its width.
        let gap = |glyph: &str, card: Rgba| -> SLine {
            SLine::new(vec![
                side(glyph),
                Seg::new(glyph.repeat(cw), Style::default().fg(card.tui()).bg(base)),
                side(glyph),
            ])
        };
        let left_pad = if compact { 2 } else { 1 };
        for (k, fi) in self.visible_files().into_iter().enumerate() {
            let Some(f) = d.files.get(fi) else { continue };
            let reviewed = d.reviewed.contains(&f.file);
            let card = if reviewed {
                t.background.raised.high
            } else {
                t.diff.bg_context
            };
            if k > 0 {
                out.push(gap("▄", card));
            }
            starts.push((fi, out.len()));
            let image = is_image(&f.file);
            let mut right: Vec<Seg> = Vec::new();
            if reviewed {
                right.push(seg("✓ ", fg(t.text.muted)));
            }
            if image {
                right.push(seg("Image", fg(t.text.muted)));
            } else {
                right.push(seg(
                    format!("+{}", f.additions),
                    fg(if reviewed {
                        t.text.muted
                    } else {
                        t.diff.text_added
                    }),
                ));
                right.push(seg(
                    format!(" -{}", f.deletions),
                    fg(if reviewed {
                        t.text.muted
                    } else {
                        t.diff.text_removed
                    }),
                ));
            }
            let counts_w = (if image {
                6
            } else {
                f.additions.to_string().len() + f.deletions.to_string().len() + 5
            }) + if reviewed { 2 } else { 0 };
            let path = locale::truncate_file_path(&f.file, cw.saturating_sub(counts_w + 2).max(1));
            let (dir, name) = match path.rfind('/') {
                Some(i) => (path[..=i].to_string(), path[i + 1..].to_string()),
                None => (String::new(), path.clone()),
            };
            let rw: usize = right.iter().map(|s| s.width()).sum();
            let mut hs = vec![
                seg(" ".repeat(left_pad), Style::default()),
                seg(dir, fg(t.text.muted)),
                seg(name, fg(if reviewed { t.text.muted } else { t.text.base })),
            ];
            let used: usize = hs.iter().map(|s| s.width()).sum();
            hs.push(seg(
                " ".repeat(cw.saturating_sub(used + rw + 1)),
                Style::default(),
            ));
            hs.extend(right);
            let h0 = row(hs, card).on_click(Some(Click::Custom(format!("diff.file:{fi}"))));
            let h1 = if reviewed {
                gap("▀", card)
            } else {
                row(vec![], card)
            };
            headers.push((fi, h0.clone(), h1.clone()));
            out.push(h0);
            out.push(h1);
            if reviewed {
                continue;
            }
            let fallback = if d.mode == "committed" && image {
                Some("Committed image preview unavailable. The working-tree image is not shown.")
            } else if f.status.as_deref() == Some("deleted") && image {
                Some("Deleted image. The previous revision is not available for preview.")
            } else if f.patch.is_empty() || image {
                Some("No patch available for this file.")
            } else {
                None
            };
            if let Some(m) = fallback {
                for line in wrap(
                    &[seg(m, fg(t.text.muted))],
                    cw.saturating_sub(left_pad + 1).max(1),
                    Wrap::Word,
                ) {
                    let mut segs = vec![seg(" ".repeat(left_pad), Style::default())];
                    segs.extend(line);
                    out.push(row(segs, card));
                }
                out.push(row(vec![], card));
                continue;
            }
            let ft = crate::ui::highlight::filetype(Some(&f.file));
            let o = crate::ui::diff::DiffOpts {
                theme: t,
                syntax: &self.syntax,
                filetype: &ft,
                split: split && f.status.as_deref() == Some("modified"),
                wrap: true,
            };
            let gutter = if compact { 1 } else { 0 };
            let base_line = out.len();
            // Rendered (highlighted) cards are cached per file: this runs on every frame.
            let key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (
                    &f.file,
                    &f.patch,
                    o.split,
                    cw,
                    gutter,
                    self.themes.epoch,
                    self.style_epoch,
                )
                    .hash(&mut h);
                h.finish()
            };
            let cached = self.diff_cache.borrow().get(&key).cloned();
            let (rendered, hunk_rows) = match cached {
                Some(r) => r,
                None => {
                    let r = crate::ui::diff::render_viewer(
                        &crate::ui::diff::parse(&f.patch),
                        cw,
                        o.split,
                        gutter,
                        &o,
                    );
                    let mut c = self.diff_cache.borrow_mut();
                    if c.len() >= 256 {
                        c.clear();
                    }
                    c.insert(key, r.clone());
                    r
                }
            };
            hunks.extend(hunk_rows.into_iter().map(|r| base_line + r));
            for line in rendered {
                out.push(row(line.segs, card));
            }
        }
        (out, starts, hunks, headers)
    }
}
