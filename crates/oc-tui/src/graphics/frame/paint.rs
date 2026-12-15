//! Frame finishing helpers (split from `frame` for size): coverage
//! hashing, reserved-cell painting, and Kitty placement emission.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::style::{Color, Modifier};

use super::super::caps::Protocol;
use super::super::{blocks, kitty, resize};
use super::{Committed, Placement};

/// Output gathered by [`Graphics::finish`]: escapes, cells to blank, sixel payloads and cells to repaint after them.
#[derive(Default)]
pub(super) struct FinishOut {
    pub(super) out: String,
    pub(super) clears: Vec<(u16, u16)>,
    pub(super) sixel_out: String,
    pub(super) repaint: Vec<(u16, u16)>,
}

/// Hash of which cells of `p` are still reserved.
pub(super) fn coverage_hash(p: &Placement, set: &HashSet<(u16, u16)>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for y in 0..p.height {
        for x in 0..p.width {
            set.contains(&((p.x + x as i32) as u16, (p.y + y as i32) as u16))
                .hash(&mut h);
        }
    }
    h.finish()
}

/// Writes the reserved cells: quadrant blocks blended over the cell background, or blank skipped cells under a
/// native image.
pub(super) fn paint_reserved(
    buf: &mut Buffer,
    p: &Placement,
    protocol: Protocol,
    set: &HashSet<(u16, u16)>,
) {
    match protocol {
        Protocol::Blocks => {
            for &(x, y) in set {
                let (cx, cy) = (x as i32 - p.x, y as i32 - p.y);
                let (ch, fg, bg) = blocks::quadrant(blocks::samples(
                    &p.picture,
                    p.src(),
                    p.width,
                    p.height,
                    cx as u32,
                    cy as u32,
                ));
                if let Some(cell) = buf.cell_mut((x, y)) {
                    let under = match cell.bg {
                        Color::Rgb(r, g, b) => [r, g, b],
                        _ => [0, 0, 0],
                    };
                    let mix = |c: [u8; 4]| {
                        let a = c[3] as u32;
                        let m = |i: usize| {
                            ((c[i] as u32 * a + under[i] as u32 * (255 - a) + 127) / 255) as u8
                        };
                        Color::Rgb(m(0), m(1), m(2))
                    };
                    cell.set_symbol(ch.encode_utf8(&mut [0; 4]));
                    cell.fg = mix(fg);
                    cell.bg = mix(bg);
                    cell.modifier = Modifier::empty();
                }
            }
        }
        Protocol::Kitty | Protocol::Sixel => {
            for &pos in set {
                if let Some(cell) = buf.cell_mut(pos) {
                    cell.set_symbol(" ");
                    cell.fg = Color::Reset;
                    cell.bg = Color::Reset;
                    cell.modifier = Modifier::empty();
                    cell.set_diff_option(CellDiffOption::Skip);
                }
            }
        }
    }
}

/// Kitty: keep an unchanged placement, or delete and (re)transmit/place it; records runs and the copy mode in
/// `entry`.
#[allow(clippy::too_many_arguments)]
pub(super) fn place_kitty(
    w: &mut FinishOut,
    p: &Placement,
    set: &HashSet<(u16, u16)>,
    id: u32,
    prev: Option<&Committed>,
    geometry_changed: bool,
    entry: &mut Committed,
    tmux: bool,
) {
    let (intact, hash) = (entry.intact, entry.hash);
    let out = &mut w.out;
    let downscaled = downscale(p);
    entry.copied = downscaled;
    let coverage_changed = prev.is_none_or(|c| c.intact != intact || c.hash != hash);
    let retransmit = prev.is_some_and(|c| {
        c.copied != downscaled
            || (downscaled
                && (c.src != p.src()
                    || c.pixel_width != p.pixel_width
                    || c.pixel_height != p.pixel_height))
    });
    if geometry_changed {
        w.clears.extend(set.iter().copied());
    }
    if prev.is_some() && !retransmit && !coverage_changed && !geometry_changed {
        entry.runs = prev.map(|c| c.runs).unwrap_or(0);
        return;
    }
    if retransmit {
        kitty::delete(out, id, None, true, tmux);
    } else if let Some(c) = prev {
        if c.intact {
            kitty::delete(out, id, Some(p.id), false, tmux);
        } else {
            for run in 0..c.runs {
                kitty::delete(out, id, Some(kitty::RUN_ID_MIN + run), false, tmux);
            }
        }
    }
    if prev.is_none() || retransmit {
        if downscaled {
            let crop = p
                .picture
                .extract(p.source_x, p.source_y, p.source_width, p.source_height);
            kitty::transmit(
                out,
                &resize::area(&crop, p.pixel_width, p.pixel_height),
                id,
                tmux,
            );
        } else {
            kitty::transmit(out, &p.picture, id, tmux);
        }
    }
    let (sx0, sy0, sw, sh) = if downscaled {
        (0, 0, p.pixel_width, p.pixel_height)
    } else {
        p.src()
    };
    if !intact {
        entry.runs = runs(out, p, set, id, (sx0, sy0, sw, sh), tmux);
    } else {
        let place = kitty::Place {
            x: p.x as u32,
            y: p.y as u32,
            width: p.width,
            height: p.height,
            source_x: sx0,
            source_y: sy0,
            source_width: sw,
            source_height: sh,
        };
        kitty::placement(out, id, p.id, place, kitty::placement_z(p.id), tmux);
    }
}

/// `kittyDownscaleApplies`: a source with at least four times the placement's pixels is sent at the placement's
/// pixel size.
pub(super) fn downscale(p: &Placement) -> bool {
    let pixel = p.pixel_width as u64 * p.pixel_height as u64;
    pixel > 0 && p.source_width as u64 * p.source_height as u64 >= pixel * 4
}

/// `kittySourceSpan`.
pub(super) fn source_span(
    origin: u32,
    length: u32,
    offset: u32,
    count: u32,
    span: u32,
) -> Option<(u32, u32)> {
    if span == 0 || count == 0 || length == 0 || offset > span || count > span - offset {
        return None;
    }
    let start = origin as u64 + (offset as u64 * length as u64) / span as u64;
    let end = (origin as u64 + ((offset + count) as u64 * length as u64).div_ceil(span as u64))
        .min(origin as u64 + length as u64);
    (end > start).then_some((start as u32, (end - start) as u32))
}

/// `writeKittyReservationRuns`: one placement per uncovered run, rows with the same coverage sharing one.
pub(super) fn runs(
    out: &mut String,
    p: &Placement,
    set: &HashSet<(u16, u16)>,
    id: u32,
    src: (u32, u32, u32, u32),
    tmux: bool,
) -> u32 {
    let at = |x: u32, y: u32| set.contains(&((p.x + x as i32) as u16, (p.y + y as i32) as u16));
    let same = |a: u32, b: u32| (0..p.width).all(|x| at(x, a) == at(x, b));
    let z = kitty::placement_z(p.id);
    let mut index = 0u32;
    let mut band = 0u32;
    while band < p.height {
        let mut end = band + 1;
        while end < p.height && same(band, end) {
            end += 1;
        }
        if let Some((sy, sh)) = source_span(src.1, src.3, band, end - band, p.height) {
            let mut x = 0;
            while x < p.width {
                if !at(x, band) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < p.width && at(x, band) {
                    x += 1;
                }
                if let Some((sx, sw)) = source_span(src.0, src.2, start, x - start, p.width) {
                    let place = kitty::Place {
                        x: p.x as u32 + start,
                        y: p.y as u32 + band,
                        width: x - start,
                        height: end - band,
                        source_x: sx,
                        source_y: sy,
                        source_width: sw,
                        source_height: sh,
                    };
                    kitty::placement(out, id, kitty::RUN_ID_MIN + index, place, z, tmux);
                    index += 1;
                }
            }
        }
        band = end;
    }
    index
}
