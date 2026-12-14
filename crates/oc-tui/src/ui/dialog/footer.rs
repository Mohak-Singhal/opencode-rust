//! Dialog footer items and the footer band layout.

use super::lines::pad;
use crate::theme::color::Rgba;
use crate::theme::resolve::Theme;
use crate::ui::text::{SLine, Seg, clip, fg, seg};

/// One footer entry (`DialogFooterAction`): the title, then its key in muted text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FooterItem {
    pub title: String,
    /// Literal key label, e.g. `enter`; `None` shows the title alone.
    pub key: Option<String>,
    /// Overrides the title and key color (e.g. a "✓ copied" confirmation).
    pub color: Option<Rgba>,
    pub disabled: bool,
}

impl FooterItem {
    pub fn new(title: impl Into<String>, key: impl Into<String>) -> FooterItem {
        let key: String = key.into();
        FooterItem {
            title: title.into(),
            key: if key.is_empty() { None } else { Some(key) },
            ..Default::default()
        }
    }
    pub fn color(mut self, c: Rgba) -> FooterItem {
        self.color = Some(c);
        self
    }
}

/// `DialogFooter`: dialog-level content and actions on the left, actions on the selection (or
/// the dialog's main action) on the right.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Footer {
    /// Free content placed first in the left group (a muted note, for example).
    pub children: Vec<Seg>,
    pub secondary: Vec<FooterItem>,
    pub primary: Vec<FooterItem>,
}

impl Footer {
    pub fn is_empty(&self) -> bool {
        self.children.is_empty() && self.secondary.is_empty() && self.primary.is_empty()
    }
}

fn item_segs(i: &FooterItem, t: &Theme) -> Vec<Seg> {
    let title_c = if i.disabled {
        t.text.action.primary.disabled
    } else {
        i.color.unwrap_or(t.text.base)
    };
    let key_c = if i.disabled {
        t.text.action.primary.disabled
    } else {
        i.color.unwrap_or(t.text.muted)
    };
    let mut v = vec![seg(i.title.clone(), fg(title_c))];
    if let Some(k) = &i.key {
        v.push(seg(format!(" {k}"), fg(key_c)));
    }
    v
}

/// Footer rows for a content width of `w` (the caller adds the side padding). Below 60 terminal
/// columns the left group stacks into a column.
pub fn footer_lines(
    f: &Footer,
    w: usize,
    narrow: bool,
    t: &Theme,
    new_designs: bool,
) -> Vec<SLine> {
    if new_designs {
        let action = |item: &FooterItem| {
            let mut segs = vec![pad(1)];
            segs.extend(item_segs(item, t));
            segs.push(pad(1));
            segs
        };
        let mut left_groups = Vec::new();
        if !f.children.is_empty() {
            left_groups.push(f.children.clone());
        }
        left_groups.extend(f.secondary.iter().map(action));
        let right_groups: Vec<Vec<Seg>> = f.primary.iter().map(action).collect();
        let pack = |groups: &[Vec<Seg>], stacked: bool| {
            let mut rows: Vec<Vec<Seg>> = Vec::new();
            let mut current = Vec::new();
            for group in groups {
                let gap = if current.is_empty() { 0 } else { 1 };
                let used = current.iter().map(Seg::width).sum::<usize>();
                let group_w = group.iter().map(Seg::width).sum::<usize>();
                if !current.is_empty() && (stacked || used + gap + group_w > w) {
                    rows.push(std::mem::take(&mut current));
                }
                if !current.is_empty() {
                    current.push(pad(1));
                }
                current.extend(clip(group, w));
            }
            if !current.is_empty() {
                rows.push(current);
            }
            rows
        };
        let mut left = pack(&left_groups, narrow);
        let mut right = pack(&right_groups, narrow);
        if left.is_empty() && right.is_empty() {
            return Vec::new();
        }
        if left.is_empty() {
            return right
                .drain(..)
                .map(|row| {
                    let used = row.iter().map(Seg::width).sum::<usize>();
                    let mut segs = vec![pad(w.saturating_sub(used))];
                    segs.extend(row);
                    SLine::new(clip(&segs, w))
                })
                .collect();
        }
        if right.is_empty() {
            return left
                .into_iter()
                .map(|row| SLine::new(clip(&row, w)))
                .collect();
        }
        let last_w = left
            .last()
            .expect("left always holds at least one row")
            .iter()
            .map(Seg::width)
            .sum::<usize>();
        let first_w = right[0].iter().map(Seg::width).sum::<usize>();
        if last_w + first_w < w {
            let right_row = right.remove(0);
            let row = left.last_mut().expect("left always holds at least one row");
            let used = row.iter().map(Seg::width).sum::<usize>();
            row.push(pad(w.saturating_sub(used + first_w)));
            row.extend(right_row);
        }
        left.extend(right);
        return left
            .into_iter()
            .map(|row| SLine::new(clip(&row, w)))
            .collect();
    }
    let mut left: Vec<Vec<Seg>> = Vec::new();
    if !f.children.is_empty() {
        left.push(f.children.clone());
    }
    for i in &f.secondary {
        left.push(item_segs(i, t));
    }
    let mut right: Vec<Seg> = Vec::new();
    for (n, i) in f.primary.iter().enumerate() {
        if n > 0 {
            right.push(pad(2));
        }
        right.extend(item_segs(i, t));
    }
    let rw: usize = right.iter().map(|s| s.width()).sum();
    let rows: Vec<Vec<Seg>> = if narrow {
        if left.is_empty() { vec![vec![]] } else { left }
    } else {
        let mut row = Vec::new();
        for (n, l) in left.into_iter().enumerate() {
            if n > 0 {
                row.push(pad(2));
            }
            row.extend(l);
        }
        vec![row]
    };
    rows.into_iter()
        .enumerate()
        .map(|(n, row)| {
            if n > 0 || right.is_empty() {
                return SLine::new(clip(&row, w));
            }
            let lw: usize = row.iter().map(|s| s.width()).sum();
            let mut segs = clip(&row, w.saturating_sub(rw));
            segs.push(pad(w.saturating_sub(lw.min(w.saturating_sub(rw)) + rw)));
            segs.extend(right.clone());
            SLine::new(segs)
        })
        .collect()
}

pub(super) fn footer_band(
    f: &Footer,
    w: usize,
    inset: usize,
    narrow: bool,
    t: &Theme,
) -> Vec<SLine> {
    let rows = footer_lines(f, w, narrow, t, true);
    if rows.is_empty() {
        return rows;
    }
    let band = t.background.raised.high.tui();
    let mut out = vec![SLine::blank().with_bg(Some(band))];
    out.extend(
        rows.into_iter()
            .map(|line| line.prefixed(&[pad(inset)]).with_bg(Some(band))),
    );
    out.push(SLine::blank().with_bg(Some(band)));
    out
}
