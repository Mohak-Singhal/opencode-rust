//! Box primitives: horizontal packing, text and blank boxes, overlay and cell drawing.

use super::BoxData;
use crate::merman::math::types::*;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn hpack(boxes: &[BoxData]) -> BoxData {
    if boxes.is_empty() {
        return blank(0, 1, 0);
    }
    let ascent = boxes.iter().map(|b| b.baseline).max().unwrap_or(0);
    let descent = boxes
        .iter()
        .map(|b| b.height - b.baseline - 1)
        .max()
        .unwrap_or(0);
    let width: i32 = boxes.iter().map(|b| b.width).sum();
    let mut result = blank(width, ascent + descent + 1, ascent);
    let mut x = 0;
    for b in boxes {
        overlay(&mut result, b, x, ascent - b.baseline);
        x += b.width;
    }
    result
}

pub(super) fn text_box(text: &str, style: Option<MathStyle>) -> BoxData {
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    let width: i32 = graphemes.iter().map(|g| cell_width(g)).sum();
    let mut result = blank(width, 1, 0);
    let mut x = 0;
    for g in graphemes {
        set_cell(&mut result, x, 0, g, style.clone());
        x += cell_width(g);
    }
    result
}

pub(super) fn blank(width: i32, height: i32, baseline: i32) -> BoxData {
    BoxData {
        width: width.max(0),
        height: height.max(1),
        baseline: baseline.max(0),
        cells: (0..height.max(1))
            .map(|_| vec![None; width.max(0) as usize])
            .collect(),
    }
}

pub(super) fn overlay(target: &mut BoxData, source: &BoxData, x: i32, y: i32) {
    for sy in 0..source.height {
        for sx in 0..source.width {
            if let Some(cell) = &source.cells[sy as usize][sx as usize] {
                let (tx, ty) = (x + sx, y + sy);
                if tx >= 0 && ty >= 0 && tx < target.width && ty < target.height {
                    target.cells[ty as usize][tx as usize] = Some(cell.clone());
                }
            }
        }
    }
}
pub(super) fn draw_horizontal(
    b: &mut BoxData,
    y: i32,
    x: i32,
    width: i32,
    ch: &str,
    style: Option<MathStyle>,
) {
    for off in 0..width {
        set_cell(b, x + off, y, ch, style.clone());
    }
}
pub(super) fn set_cell(b: &mut BoxData, x: i32, y: i32, ch: &str, style: Option<MathStyle>) {
    if x < 0 || y < 0 || x >= b.width || y >= b.height {
        return;
    }
    b.cells[y as usize][x as usize] = Some(MathCell {
        ch: ch.to_string(),
        style,
    });
}
