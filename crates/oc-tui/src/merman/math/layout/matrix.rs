//! Layout of delimited groups and matrices, and delimiter glyph selection.

use super::boxes::{blank, hpack, overlay, set_cell, text_box};
use super::{BoxData, LayoutContext, layout_node};
use crate::merman::math::types::*;

pub(super) fn layout_delimited(
    left: &str,
    body_node: &MathNode,
    right: &str,
    ctx: &LayoutContext,
) -> BoxData {
    let body = layout_node(body_node, ctx);
    let left_box = delimiter_box(left, body.height, body.baseline, true, ctx.style.clone());
    let right_box = delimiter_box(right, body.height, body.baseline, false, ctx.style.clone());
    hpack(&[left_box, body, right_box])
}

pub(super) fn layout_matrix(
    rows: &[Vec<MathNode>],
    env: MatrixEnvironment,
    columns: Option<&str>,
    ctx: &LayoutContext,
) -> BoxData {
    let cell_rows: Vec<Vec<BoxData>> = rows
        .iter()
        .map(|r| r.iter().map(|c| layout_node(c, ctx)).collect())
        .collect();
    let column_letters: Vec<char> = columns
        .map(|c| c.chars().filter(|x| matches!(x, 'l' | 'c' | 'r')).collect())
        .unwrap_or_default();
    let rules: Vec<i32> = columns
        .map(|c| {
            c.split(['l', 'c', 'r'])
                .map(|part| part.len() as i32)
                .collect()
        })
        .unwrap_or_default();
    let column_count = column_letters
        .len()
        .max(cell_rows.iter().map(|r| r.len()).max().unwrap_or(0));
    let column_widths: Vec<i32> = (0..column_count)
        .map(|col| {
            cell_rows
                .iter()
                .map(|r| r.get(col).map(|b| b.width).unwrap_or(0))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let row_ascents: Vec<i32> = cell_rows
        .iter()
        .map(|r| r.iter().map(|b| b.baseline).max().unwrap_or(0))
        .collect();
    let row_descents: Vec<i32> = cell_rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|b| b.height - b.baseline - 1)
                .max()
                .unwrap_or(0)
        })
        .collect();
    let row_heights: Vec<i32> = row_ascents
        .iter()
        .zip(&row_descents)
        .map(|(a, d)| a + 1 + d)
        .collect();
    let aligned = matches!(env, MatrixEnvironment::Aligned | MatrixEnvironment::Align);
    let column_gap = if env == MatrixEnvironment::Cases || aligned {
        2
    } else {
        1
    };
    let gaps: Vec<i32> = (0..=column_count)
        .map(|boundary| {
            let edge = boundary == 0 || boundary == column_count;
            let rule = rules.get(boundary).copied().unwrap_or(0);
            if rule > 0 {
                rule + if edge { 1 } else { 2 }
            } else if edge {
                0
            } else {
                column_gap
            }
        })
        .collect();
    let width: i32 = column_widths.iter().sum::<i32>() + gaps.iter().sum::<i32>();
    let height = (row_heights.iter().sum::<i32>() + (rows.len().saturating_sub(1)) as i32).max(1);
    let mut result = blank(width, height, height / 2);
    let mut y = 0i32;
    for (row_index, cells) in cell_rows.iter().enumerate() {
        let mut x = gaps[0];
        for col in 0..column_count {
            let cw = column_widths[col];
            if let Some(cell) = cells.get(col) {
                let alignment = column_letters.get(col).copied().unwrap_or(
                    if env == MatrixEnvironment::Cases {
                        'l'
                    } else if aligned {
                        if col % 2 == 0 { 'r' } else { 'l' }
                    } else {
                        'c'
                    },
                );
                let cell_x = x + match alignment {
                    'l' => 0,
                    'r' => cw - cell.width,
                    _ => (cw - cell.width) / 2,
                };
                let cell_y = y + row_ascents[row_index] - cell.baseline;
                overlay(&mut result, cell, cell_x, cell_y);
            }
            x += cw + gaps[col + 1];
        }
        y += row_heights[row_index] + 1;
    }
    let mut boundary_x = 0i32;
    for (boundary, &gap) in gaps.iter().enumerate().take(column_count + 1) {
        for rule in 0..rules.get(boundary).copied().unwrap_or(0) {
            for row in 0..height {
                set_cell(
                    &mut result,
                    boundary_x + if boundary == 0 { 0 } else { 1 } + rule,
                    row,
                    "│",
                    ctx.style.clone(),
                );
            }
        }
        boundary_x += gap + column_widths.get(boundary).copied().unwrap_or(0);
    }
    if let Some((l, r)) = matrix_delimiters(env) {
        let baseline = result.baseline;
        return hpack(&[
            delimiter_box(l, height, baseline, true, ctx.style.clone()),
            result,
            delimiter_box(r, height, baseline, false, ctx.style.clone()),
        ]);
    }
    result
}

fn delimiter_box(
    delimiter: &str,
    height: i32,
    baseline: i32,
    left: bool,
    style: Option<MathStyle>,
) -> BoxData {
    if delimiter.is_empty() {
        return blank(0, height, baseline);
    }
    if height <= 1 {
        return text_box(delimiter, style);
    }
    let glyphs = delimiter_glyphs(delimiter);
    let width = [glyphs.0, glyphs.1, glyphs.2]
        .iter()
        .map(|g| cell_width(g))
        .max()
        .unwrap_or(1);
    let mut result = blank(width, height, baseline);
    for y in 0..height {
        let glyph = if y == 0 {
            glyphs.0
        } else if y == height - 1 {
            glyphs.2
        } else {
            glyphs.1
        };
        set_cell(&mut result, 0, y, glyph, style.clone());
    }
    if (delimiter == "{" || delimiter == "}") && height >= 3 {
        set_cell(
            &mut result,
            0,
            height / 2,
            if left { "⎨" } else { "⎬" },
            style,
        );
    }
    result
}

fn delimiter_glyphs(d: &str) -> (&'static str, &'static str, &'static str) {
    match d {
        "(" => ("⎛", "⎜", "⎝"),
        ")" => ("⎞", "⎟", "⎠"),
        "[" => ("⎡", "⎢", "⎣"),
        "]" => ("⎤", "⎥", "⎦"),
        "{" => ("⎧", "⎪", "⎩"),
        "}" => ("⎫", "⎪", "⎭"),
        "⌊" => ("│", "│", "⌊"),
        "⌋" => ("│", "│", "⌋"),
        "⌈" => ("⌈", "│", "│"),
        "⌉" => ("⌉", "│", "│"),
        "⟨" => ("/", "│", "\\"),
        "⟩" => ("\\", "│", "/"),
        _ => {
            // leak-free fallback: map known singles, else use delimiter Box via thread_local? Use static matches.
            match d {
                "│" => ("│", "│", "│"),
                "║" => ("║", "║", "║"),
                _ => (" ", " ", " "),
            }
        }
    }
}

fn matrix_delimiters(env: MatrixEnvironment) -> Option<(&'static str, &'static str)> {
    Some(match env {
        MatrixEnvironment::Pmatrix => ("(", ")"),
        MatrixEnvironment::Bmatrix => ("[", "]"),
        MatrixEnvironment::BMatrixCap => ("{", "}"),
        MatrixEnvironment::Vmatrix => ("│", "│"),
        MatrixEnvironment::VMatrixCap => ("║", "║"),
        MatrixEnvironment::Cases => ("{", ""),
        _ => return None,
    })
}
