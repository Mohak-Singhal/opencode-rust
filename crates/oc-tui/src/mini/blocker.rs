//! Blocker docks in the footer: the permission body (`src/mini/footer.permission.tsx`) and the form
//! body (`src/mini/footer.form.tsx`) over the shared state machines.

use super::cell::{Buffer, Color, StyledChunk, attr};
use super::form_shared::*;
use super::permission_shared::*;
use super::structured;
use super::text::{WrapMode, layout};
use super::textarea::TextArea;
use super::theme::{BlockTheme, FooterTheme};
use super::types::{MiniForm, MiniPermission};
use crate::keymap::Stroke;
use crate::ui::form as uf;
use crate::util::locale::{self, width as sw};
use serde_json::Value;

mod form;
mod permission;

pub use form::{FormBody, FormOutcome};
pub use permission::PermissionBody;

fn text_rows(text: &str, fg: Color, width: usize, mode: WrapMode) -> Vec<Vec<StyledChunk>> {
    layout(&[StyledChunk::plain(text, fg)], width.max(1), mode, false)
        .into_iter()
        .map(|l| l.chunks)
        .collect()
}

fn chunk_rows(chunks: &[StyledChunk], width: usize, mode: WrapMode) -> Vec<Vec<StyledChunk>> {
    layout(chunks, width.max(1), mode, false)
        .into_iter()
        .map(|l| l.chunks)
        .collect()
}

fn draw_rows(
    buf: &mut Buffer,
    x: usize,
    y: usize,
    rows: &[Vec<StyledChunk>],
    width: usize,
    max_y: usize,
) -> usize {
    for (n, r) in rows.iter().enumerate() {
        if y + n >= max_y {
            break;
        }
        buf.draw_chunks(x as i32, (y + n) as i32, r, width);
    }
    rows.len()
}

/// A content block in a scroll box: rows of chunks laid at a column offset.
struct Block {
    x: usize,
    rows: Vec<Vec<StyledChunk>>,
    buf: Option<Buffer>,
}

impl Block {
    fn height(&self) -> usize {
        self.buf
            .as_ref()
            .map(|b| b.height as usize)
            .unwrap_or(self.rows.len())
    }
}

/// Lay out blocks with `gap` rows between them into a scroll viewport.
/// A scroll box at (x, y) of `width` x `height` (`width` includes the scrollbar column); the viewport
/// has `vpl`/`vpr` padding. `scrollbar`: (track, thumb, always visible).
#[allow(clippy::too_many_arguments)]
fn scroll_view(
    buf: &mut Buffer,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    blocks: &[Block],
    gap: usize,
    scroll: usize,
    scrollbar: Option<(Color, Color, bool)>,
    vpl: usize,
    vpr: usize,
) {
    let total: usize =
        blocks.iter().map(|b| b.height()).sum::<usize>() + gap * blocks.len().saturating_sub(1);
    let overflow = total > height;
    let bar = scrollbar.filter(|s| s.2 || overflow);
    let x = x + vpl;
    let width = width.saturating_sub(vpl);
    let content_w = width.saturating_sub(vpr + usize::from(bar.is_some()));
    let mut canvas = Buffer::new(content_w.max(1) as u16, total.max(1) as u16);
    let mut cy = 0;
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            cy += gap;
        }
        match &b.buf {
            Some(src) => super::markdown::blit(&mut canvas, src, b.x as i32, cy as i32),
            None => {
                for (r, row) in b.rows.iter().enumerate() {
                    canvas.draw_chunks(
                        b.x as i32,
                        (cy + r) as i32,
                        row,
                        content_w.saturating_sub(b.x),
                    );
                }
            }
        }
        cy += b.height();
    }
    let scroll = scroll.min(total.saturating_sub(height));
    for r in 0..height.min(total.saturating_sub(scroll)) {
        for cx in 0..content_w {
            let cell = canvas.get(cx as u16, (scroll + r) as u16).clone();
            if cell.glyph == super::cell::Glyph::Empty {
                continue;
            }
            let i = (y + r) * buf.width as usize + x + cx;
            if i < buf.cells.len() && x + cx < buf.width as usize {
                let bg = buf.cells[i].bg;
                buf.cells[i] = cell;
                if buf.cells[i].bg.a == 0 {
                    buf.cells[i].bg = bg;
                }
            }
        }
    }
    if let Some((track, thumb, _)) = bar {
        draw_scrollbar(
            buf,
            x + width - 1,
            y,
            height,
            total,
            height,
            scroll,
            track,
            thumb,
        );
    }
}

/// OpenTUI's vertical `ScrollBar` slider (`sliderThumb` in half-cell units, `▀`/`▄` ends).
#[allow(clippy::too_many_arguments)]
pub fn draw_scrollbar(
    buf: &mut Buffer,
    sx: usize,
    y: usize,
    height: usize,
    content: usize,
    viewport: usize,
    scroll: usize,
    track: Color,
    thumb: Color,
) {
    let track_size = (height * 2) as f64;
    let range = content.saturating_sub(viewport) as f64;
    let (size, start) = if range == 0.0 {
        (track_size, 0.0)
    } else {
        let viewport_size = (viewport as f64).max(1.0);
        let content_size = range + viewport_size;
        let size = if content_size <= viewport_size {
            track_size
        } else {
            (track_size * (viewport_size / content_size))
                .floor()
                .min(track_size)
                .max(1.0)
        };
        let ratio = (scroll as f64).min(range) / range;
        let offset = ratio * (track_size - size);
        let lower = offset.floor();
        (
            size,
            if offset - lower < 0.5 {
                lower
            } else {
                lower + 1.0
            },
        )
    };
    let end = start + size;
    for r in 0..height {
        buf.fill_rect(sx as i32, (y + r) as i32, 1, 1, track);
        let cell_start = (r * 2) as f64;
        let in_cell = start.max(cell_start);
        let coverage = end.min(cell_start + 2.0) - in_cell;
        let ch = if coverage >= 2.0 {
            "█"
        } else if coverage > 0.0 {
            if in_cell == cell_start { "▀" } else { "▄" }
        } else {
            continue;
        };
        buf.draw_chunks(
            sx as i32,
            (y + r) as i32,
            &[StyledChunk {
                text: ch.into(),
                fg: thumb,
                bg: track,
                attrs: 0,
            }],
            1,
        );
    }
}

/// A choice row: ordinal, label rows, description rows, inline description, active.
type ChoiceRow = (
    String,
    Vec<Vec<StyledChunk>>,
    Vec<Vec<StyledChunk>>,
    Option<Vec<StyledChunk>>,
    bool,
);
