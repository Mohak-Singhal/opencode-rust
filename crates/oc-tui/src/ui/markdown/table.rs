//! Table cell accumulation and box-drawn table layout.

use crate::ui::text::{SLine, Seg, Wrap, wrap};
use ratatui::style::Style;

#[derive(Default)]
pub(super) struct Table {
    pub(super) rows: Vec<Vec<Vec<Seg>>>,
    pub(super) cell: Vec<Seg>,
    pub(super) row: Vec<Vec<Seg>>,
    pub(super) head_rows: usize,
    pub(super) in_head: bool,
}

pub(super) fn render_table(t: &Table, width: usize, border: Style) -> Vec<SLine> {
    let cols = t.rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return vec![];
    }
    let mut widths = vec![1usize; cols];
    for r in &t.rows {
        for (i, cell) in r.iter().enumerate() {
            let w: usize = cell.iter().map(|s| s.width()).sum();
            widths[i] = widths[i].max(w);
        }
    }
    // Shrink columns to fit: each column has padding 1 on both sides plus borders.
    let overhead = cols * 3 + 1;
    while widths.iter().sum::<usize>() + overhead > width && widths.iter().any(|w| *w > 3) {
        let (i, _) = widths
            .iter()
            .enumerate()
            .max_by_key(|(_, w)| **w)
            .expect("widths is non-empty");
        widths[i] -= 1;
    }
    let rule = |l: &str, m: &str, r: &str| -> SLine {
        let mut s = l.to_string();
        for (i, w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            s.push_str(if i + 1 == cols { r } else { m });
        }
        SLine::new(vec![Seg::new(s, border)])
    };
    let mut out = vec![rule("┌", "┬", "┐")];
    for (ri, r) in t.rows.iter().enumerate() {
        let wrapped: Vec<Vec<Vec<Seg>>> = (0..cols)
            .map(|i| {
                let cell = r.get(i).cloned().unwrap_or_default();
                wrap(&cell, widths[i], Wrap::Word)
            })
            .collect();
        let h = wrapped.iter().map(|c| c.len()).max().unwrap_or(1);
        for li in 0..h {
            let mut segs = vec![Seg::new("│", border)];
            for (i, w) in widths.iter().enumerate() {
                segs.push(Seg::new(" ", Style::default()));
                let line = wrapped[i].get(li).cloned().unwrap_or_default();
                let lw: usize = line.iter().map(|s| s.width()).sum();
                segs.extend(line);
                segs.push(Seg::new(
                    " ".repeat(w.saturating_sub(lw) + 1),
                    Style::default(),
                ));
                segs.push(Seg::new("│", border));
            }
            out.push(SLine::new(segs));
        }
        if ri + 1 < t.rows.len() {
            out.push(rule("├", "┼", "┤"));
        }
    }
    out.push(rule("└", "┴", "┘"));
    out
}
