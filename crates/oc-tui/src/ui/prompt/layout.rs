//! Visual layout: wrapped rows, cursor positions, vertical movement and rendering.

use super::{ChipKind, Editor};
use crate::ui::text::Seg;
use crate::util::locale::{graphemes, width};
use ratatui::style::Style;

impl Editor {
    /// Visual layout: lines of (byte start, byte end) at the given width (char wrap like the
    /// OpenTUI textarea in word mode is approximated by word wrap).
    pub fn layout(&self, w: usize) -> Vec<(usize, usize)> {
        let w = w.max(1);
        let mut out = Vec::new();
        let mut line_start = 0;
        for (li, line) in self.text.split('\n').enumerate() {
            let _ = li;
            let base = line_start;
            let gs: Vec<(usize, &str)> =
                unicode_segmentation::UnicodeSegmentation::grapheme_indices(line, true).collect();
            if gs.is_empty() {
                out.push((base, base));
            }
            let mut start = 0usize; // index into gs
            while start < gs.len() {
                let mut used = 0;
                let mut end = start;
                let mut last_space: Option<usize> = None;
                while end < gs.len() {
                    let gw = width(gs[end].1);
                    if used + gw > w {
                        break;
                    }
                    if gs[end].1 == " " {
                        last_space = Some(end);
                    }
                    used += gw;
                    end += 1;
                }
                if end < gs.len()
                    && let Some(sp) = last_space
                    && sp > start
                {
                    end = sp + 1;
                }
                if end == start {
                    end = start + 1;
                }
                let bs = base + gs[start].0;
                let be = if end < gs.len() {
                    base + gs[end].0
                } else {
                    base + line.len()
                };
                out.push((bs, be));
                start = end;
            }
            line_start += line.len() + 1;
        }
        if out.is_empty() {
            out.push((0, 0));
        }
        out
    }

    /// (visual row, column) of the cursor.
    pub fn cursor_pos(&self, w: usize) -> (usize, usize) {
        let lay = self.layout(w);
        for (i, (s, e)) in lay.iter().enumerate() {
            let next_start = lay.get(i + 1).map(|n| n.0);
            let at_end_belongs = next_start.is_none_or(|ns| ns > *e);
            if self.cursor >= *s && (self.cursor < *e || (self.cursor == *e && at_end_belongs)) {
                return (i, width(&self.text[*s..self.cursor]));
            }
        }
        let last = lay.len() - 1;
        (
            last,
            width(&self.text[lay[last].0..self.cursor.min(self.text.len())]),
        )
    }

    fn offset_at(&self, w: usize, row: usize, col: usize) -> usize {
        let lay = self.layout(w);
        let (s, e) = lay[row.min(lay.len() - 1)];
        let mut used = 0;
        for (o, g) in
            unicode_segmentation::UnicodeSegmentation::grapheme_indices(&self.text[s..e], true)
        {
            let gw = width(g);
            if used + gw > col || g == "\n" {
                return s + o;
            }
            used += gw;
        }
        e
    }

    /// Move one visual line up; returns false at the first row.
    pub fn up(&mut self, w: usize) -> bool {
        let (row, col) = self.cursor_pos(w);
        if row == 0 {
            return false;
        }
        let goal = *self.goal.get_or_insert(col);
        self.cursor = self.offset_at(w, row - 1, goal);
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.start;
        }
        true
    }

    pub fn down(&mut self, w: usize) -> bool {
        let (row, col) = self.cursor_pos(w);
        if row + 1 >= self.layout(w).len() {
            return false;
        }
        let goal = *self.goal.get_or_insert(col);
        self.cursor = self.offset_at(w, row + 1, goal);
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.end;
        }
        true
    }

    /// Display-width offset (`promptOffsetWidth`) of a byte position.
    pub fn display_offset(&self, byte: usize) -> usize {
        let mut n = 0;
        for g in graphemes(&self.text[..byte.min(self.text.len())]) {
            n += if g == "\n" { 1 } else { width(g) };
        }
        n
    }

    pub(super) fn byte_of_display(&self, off: usize) -> usize {
        let mut n = 0;
        for (o, g) in
            unicode_segmentation::UnicodeSegmentation::grapheme_indices(self.text.as_str(), true)
        {
            if n >= off {
                return o;
            }
            n += if g == "\n" { 1 } else { width(g) };
        }
        self.text.len()
    }

    /// Styled segments per visual line, with chip styles.
    pub fn render(
        &self,
        w: usize,
        base: Style,
        chip_style: &dyn Fn(ChipKind) -> Style,
    ) -> Vec<Vec<Seg>> {
        let lay = self.layout(w);
        lay.iter()
            .map(|(s, e)| {
                let mut segs: Vec<Seg> = Vec::new();
                let mut pos = *s;
                let slice_end = *e;
                while pos < slice_end {
                    let chip = self.chips.iter().find(|c| pos >= c.start && pos < c.end);
                    let (end, style) = match chip {
                        Some(c) => (c.end.min(slice_end), chip_style(c.kind)),
                        None => {
                            let next = self
                                .chips
                                .iter()
                                .filter(|c| c.start > pos)
                                .map(|c| c.start)
                                .min()
                                .unwrap_or(slice_end)
                                .min(slice_end);
                            (next, base)
                        }
                    };
                    let t = self.text[pos..end].trim_end_matches('\n');
                    if !t.is_empty() {
                        segs.push(Seg::new(t.to_string(), style));
                    }
                    pos = end;
                }
                segs
            })
            .collect()
    }
}
