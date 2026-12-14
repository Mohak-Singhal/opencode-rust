//! Borderless column table layout and rendering.

use super::MdStyle;
use super::inline::inline_chunks;
use crate::mini::cell::{Buffer, Color, Glyph, StyledChunk};
use crate::mini::text::{WrapMode, layout};

fn allocate_proportional(widths: &[usize], target: usize, min: usize) -> Vec<usize> {
    let base: Vec<usize> = widths.iter().map(|w| (*w).max(min)).collect();
    let total: usize = base.iter().sum();
    let capacity: Vec<usize> = base.iter().map(|w| w - min).collect();
    let n = base.len();
    let mut growth = vec![0usize; n];
    let available = (target.saturating_sub(min * n)).min(total - min * n);
    if available == 0 {
        return vec![min; n];
    }
    if available == capacity.iter().sum::<usize>() {
        return base;
    }
    let weights: Vec<f64> = capacity.iter().map(|c| (*c as f64).sqrt()).collect();
    let mut active: Vec<(usize, usize, f64)> = capacity
        .iter()
        .enumerate()
        .filter(|(_, w)| **w > 0)
        .map(|(i, w)| (i, *w, weights[i]))
        .collect();
    active.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    if active.len() == n && capacity.iter().all(|c| *c == capacity[0]) {
        let shared = available / n;
        let rem = available % n;
        return (0..n)
            .map(|i| min + shared + usize::from(i < rem))
            .collect();
    }
    let mut remaining = available as f64;
    let mut total_weight: f64 = active.iter().map(|a| a.2).sum();
    for (idx, w, weight) in &active {
        if remaining / total_weight <= *weight {
            break;
        }
        growth[*idx] = *w;
        remaining -= *w as f64;
        total_weight -= weight;
    }
    let level = remaining / total_weight;
    for (idx, w, weight) in &active {
        if growth[*idx] == *w {
            continue;
        }
        growth[*idx] = (*w).min((level * weight).floor() as usize);
    }
    let cmp = |lg: usize, lc: usize, rg: usize, rc: usize| {
        ((lg * lg * rc) as u128).cmp(&((rg * rg * lc) as u128))
    };
    let mut allocated: usize = growth.iter().sum();
    while allocated > available {
        let mut worst: Option<usize> = None;
        for i in 0..n {
            if growth[i] == 0 {
                continue;
            }
            let better = match worst {
                None => true,
                Some(w) => {
                    let c = cmp(growth[i], capacity[i], growth[w], capacity[w]);
                    c == std::cmp::Ordering::Greater || (c == std::cmp::Ordering::Equal && i > w)
                }
            };
            if better {
                worst = Some(i);
            }
        }
        let Some(w) = worst else { break };
        growth[w] -= 1;
        allocated -= 1;
    }
    while allocated < available {
        let mut best: Option<usize> = None;
        for i in 0..n {
            if growth[i] >= capacity[i] {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => {
                    cmp(growth[i] + 1, capacity[i], growth[b] + 1, capacity[b])
                        == std::cmp::Ordering::Less
                }
            };
            if better {
                best = Some(i);
            }
        }
        let Some(b) = best else { break };
        growth[b] += 1;
        allocated += 1;
    }
    growth.iter().map(|g| g + min).collect()
}

/// Borderless `columns` table (`TextTableRenderable`, `widthMode: "content"`, gap 2, word wrap).
pub(super) fn table(header: &[String], rows: &[Vec<String>], width: usize, st: &MdStyle) -> Buffer {
    let cols = header.len();
    let mut cells: Vec<Vec<Vec<StyledChunk>>> =
        vec![header.iter().map(|h| inline_chunks(h, st, true)).collect()];
    for r in rows {
        cells.push(
            (0..cols)
                .map(|i| inline_chunks(r.get(i).map(|s| s.as_str()).unwrap_or(""), st, false))
                .collect(),
        );
    }
    let measure = |c: &[StyledChunk]| {
        layout(c, usize::MAX / 4, WrapMode::None, false)
            .iter()
            .map(|l| l.width)
            .max()
            .unwrap_or(0)
    };
    let mut intrinsic = vec![1usize; cols];
    for row in &cells {
        for (i, c) in row.iter().enumerate() {
            intrinsic[i] = intrinsic[i].max(measure(c).max(1));
        }
    }
    let gap = 2;
    let max_content = (width.saturating_sub(gap * cols.saturating_sub(1))).max(1);
    let current: usize = intrinsic.iter().sum();
    let widths = if current <= max_content {
        intrinsic
    } else {
        allocate_proportional(&intrinsic, max_content, 1)
    };
    let mut row_heights = Vec::new();
    let mut laid: Vec<Vec<Vec<crate::mini::text::VLine>>> = Vec::new();
    for row in &cells {
        let mut h = 1;
        let mut lrow = Vec::new();
        for (i, c) in row.iter().enumerate() {
            let l = layout(c, widths[i].max(1), WrapMode::Word, false);
            h = h.max(l.len());
            lrow.push(l);
        }
        row_heights.push(h);
        laid.push(lrow);
    }
    let total_h: usize = row_heights.iter().sum();
    let mut buf = Buffer::new(width as u16, total_h.max(1) as u16);
    for y in 0..buf.height {
        for x in 0..buf.width {
            buf.set_blend(
                x as i32,
                y as i32,
                Glyph::Text(" ".into()),
                Color::WHITE,
                Color::TRANSPARENT,
                0,
            );
        }
    }
    let mut y = 0;
    for (ri, lrow) in laid.iter().enumerate() {
        let mut x = 0;
        for (ci, lines) in lrow.iter().enumerate() {
            for (li, l) in lines.iter().enumerate().take(row_heights[ri]) {
                buf.draw_chunks(x as i32, (y + li) as i32, &l.chunks, widths[ci]);
            }
            x += widths[ci] + gap;
        }
        y += row_heights[ri];
    }
    buf
}
