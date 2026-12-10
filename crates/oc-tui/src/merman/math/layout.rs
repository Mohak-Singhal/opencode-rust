//! Port of upstream `packages/latex/src/layout.ts`.
use super::types::*;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
struct BoxData {
    width: i32,
    height: i32,
    baseline: i32,
    cells: Vec<Vec<Option<MathCell>>>,
}

#[derive(Clone, Debug)]
struct LayoutContext {
    display_mode: bool,
    compact_scripts: bool,
    inline: bool,
    style: Option<MathStyle>,
    variant: Option<MathVariant>,
}

const SUPERSCRIPTS: [(&str, &str); 16] = [
    ("0", "⁰"),
    ("1", "¹"),
    ("2", "²"),
    ("3", "³"),
    ("4", "⁴"),
    ("5", "⁵"),
    ("6", "⁶"),
    ("7", "⁷"),
    ("8", "⁸"),
    ("9", "⁹"),
    ("+", "⁺"),
    ("-", "⁻"),
    ("=", "⁼"),
    ("(", "⁽"),
    (")", "⁾"),
    ("n", "ⁿ"),
];
const SUPERSCRIPTS_I: [(&str, &str); 1] = [("i", "ⁱ")];
const SUBSCRIPTS: [(&str, &str); 21] = [
    ("0", "₀"),
    ("1", "₁"),
    ("2", "₂"),
    ("3", "₃"),
    ("4", "₄"),
    ("5", "₅"),
    ("6", "₆"),
    ("7", "₇"),
    ("8", "₈"),
    ("9", "₉"),
    ("+", "₊"),
    ("-", "₋"),
    ("=", "₌"),
    ("(", "₍"),
    (")", "₎"),
    ("a", "ₐ"),
    ("e", "ₑ"),
    ("h", "ₕ"),
    ("i", "ᵢ"),
    ("j", "ⱼ"),
    ("k", "ₖ"),
];
const SUBSCRIPTS_MORE: [(&str, &str); 8] = [
    ("l", "ₗ"),
    ("m", "ₘ"),
    ("n", "ₙ"),
    ("o", "ₒ"),
    ("p", "ₚ"),
    ("r", "ᵣ"),
    ("s", "ₛ"),
    ("t", "ₜ"),
];
const SUBSCRIPTS_X: [(&str, &str); 1] = [("x", "ₓ")];
const INLINE_SUPERSCRIPTS: [(&str, &str); 40] = [
    ("a", "ᵃ"),
    ("b", "ᵇ"),
    ("c", "ᶜ"),
    ("d", "ᵈ"),
    ("e", "ᵉ"),
    ("f", "ᶠ"),
    ("g", "ᵍ"),
    ("h", "ʰ"),
    ("j", "ʲ"),
    ("k", "ᵏ"),
    ("l", "ˡ"),
    ("m", "ᵐ"),
    ("o", "ᵒ"),
    ("p", "ᵖ"),
    ("r", "ʳ"),
    ("s", "ˢ"),
    ("t", "ᵗ"),
    ("u", "ᵘ"),
    ("v", "ᵛ"),
    ("w", "ʷ"),
    ("x", "ˣ"),
    ("y", "ʸ"),
    ("z", "ᶻ"),
    ("A", "ᴬ"),
    ("B", "ᴮ"),
    ("D", "ᴰ"),
    ("E", "ᴱ"),
    ("G", "ᴳ"),
    ("H", "ᴴ"),
    ("I", "ᴵ"),
    ("J", "ᴶ"),
    ("K", "ᴷ"),
    ("L", "ᴸ"),
    ("M", "ᴹ"),
    ("N", "ᴺ"),
    ("O", "ᴼ"),
    ("P", "ᴾ"),
    ("R", "ᴿ"),
    ("T", "ᵀ"),
    ("U", "ᵁ"),
];
const INLINE_SUPERSCRIPTS2: [(&str, &str); 14] = [
    ("V", "ⱽ"),
    ("W", "ᵂ"),
    ("α", "ᵅ"),
    ("β", "ᵝ"),
    ("γ", "ᵞ"),
    ("δ", "ᵟ"),
    ("ε", "ᵋ"),
    ("θ", "ᶿ"),
    ("ι", "ᶥ"),
    ("ϕ", "ᵠ"),
    ("φ", "ᵠ"),
    ("χ", "ᵡ"),
    ("′", "′"),
    ("", ""),
];
const INLINE_SUBSCRIPTS: [(&str, &str); 6] = [
    ("β", "ᵦ"),
    ("γ", "ᵧ"),
    ("ρ", "ᵨ"),
    ("ϕ", "ᵩ"),
    ("φ", "ᵩ"),
    ("χ", "ᵪ"),
];

pub fn layout_math(node: &MathNode, options: &RenderLatexOptions) -> MathLayoutData {
    let context = LayoutContext {
        display_mode: options.display_mode.unwrap_or(true),
        compact_scripts: options.compact_scripts.unwrap_or(true),
        inline: options.inline.unwrap_or(false),
        style: options.color.as_ref().map(|c| MathStyle {
            color: Some(c.clone()),
            ..Default::default()
        }),
        variant: None,
    };
    let b = layout_node(node, &context);
    MathLayoutData {
        width: b.width,
        height: b.height,
        baseline: b.baseline,
        cells: b.cells,
    }
}

fn layout_node(node: &MathNode, ctx: &LayoutContext) -> BoxData {
    match node {
        MathNode::Row(body) => layout_row(body, ctx),
        MathNode::Symbol { value, .. } | MathNode::Text(value) => {
            text_box(&apply_variant(value, ctx.variant), ctx.style.clone())
        }
        MathNode::Operator { value, .. } => {
            text_box(&apply_variant(value, ctx.variant), ctx.style.clone())
        }
        MathNode::Space(w) => blank(*w, 1, 0),
        MathNode::Fraction {
            numerator,
            denominator,
            bar,
            numerator_align,
        } => layout_fraction(numerator, denominator, *bar, *numerator_align, ctx),
        MathNode::Root { body, index } => layout_root(body, index.as_deref(), ctx),
        MathNode::Scripts {
            base,
            superscript,
            subscript,
        } => layout_scripts(base, superscript.as_deref(), subscript.as_deref(), ctx),
        MathNode::Delimited { left, body, right } => layout_delimited(left, body, right, ctx),
        MathNode::Matrix {
            rows,
            environment,
            columns,
        } => layout_matrix(rows, *environment, columns.as_deref(), ctx),
        MathNode::Brace { body, over } => layout_brace(body, *over, ctx),
        MathNode::Accent { accent, body } => layout_accent(*accent, body, ctx),
        MathNode::Variant { variant, body } => layout_node(body, &with_variant(ctx, *variant)),
        MathNode::OverUnder { base, over, under } => {
            layout_over_under(base, over.as_deref(), under.as_deref(), ctx)
        }
        MathNode::Color { color, body } => {
            let mut c2 = ctx.clone();
            let mut st = c2.style.clone().unwrap_or_default();
            st.color = Some(color.clone());
            c2.style = Some(st);
            layout_node(body, &c2)
        }
    }
}

fn layout_row(nodes: &[MathNode], ctx: &LayoutContext) -> BoxData {
    if nodes.is_empty() {
        return blank(0, 1, 0);
    }
    let mut boxes: Vec<BoxData> = Vec::new();
    let mut previous_role: Option<SymbolRole> = None;
    for (index, node) in nodes.iter().enumerate() {
        let raw_role = node_role(node);
        let role = normalize_binary_role(
            raw_role,
            previous_role,
            next_significant_role(nodes, index + 1),
        );
        if needs_math_space(previous_role, role, boxes.len()) {
            boxes.push(blank(1, 1, 0));
        }
        boxes.push(layout_node(node, ctx));
        if !matches!(node, MathNode::Space(_)) {
            previous_role = Some(role.unwrap_or(SymbolRole::Ordinary));
        }
    }
    hpack(&boxes)
}

fn layout_fraction(
    num_node: &MathNode,
    den_node: &MathNode,
    bar: bool,
    align: Option<NumeratorAlign>,
    ctx: &LayoutContext,
) -> BoxData {
    let numerator = layout_node(num_node, ctx);
    let denominator = layout_node(den_node, ctx);
    let width = numerator.width.max(denominator.width) + 2;
    let gap = 1;
    let height = numerator.height + denominator.height + gap;
    let baseline = numerator.height;
    let mut result = blank(width, height, baseline);
    let numerator_x = match align {
        Some(NumeratorAlign::Left) => 1,
        Some(NumeratorAlign::Right) => width - numerator.width - 1,
        None => (width - numerator.width) / 2,
    };
    overlay(&mut result, &numerator, numerator_x, 0);
    if bar {
        draw_horizontal(
            &mut result,
            numerator.height,
            0,
            width,
            "─",
            ctx.style.clone(),
        );
    }
    overlay(
        &mut result,
        &denominator,
        (width - denominator.width) / 2,
        numerator.height + gap,
    );
    result
}

fn layout_root(
    body_node: &MathNode,
    index_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let body = layout_node(body_node, ctx);
    let index = index_node.map(|n| layout_node(n, ctx));
    let index_width = index.as_ref().map(|i| (i.width - 1).max(0)).unwrap_or(0);
    let top = (index.as_ref().map(|i| i.height).unwrap_or(1) - 1).max(0);
    let body_x = index_width + 2;
    let width = body_x + body.width;
    let height = top + body.height + 1;
    let baseline = top + body.baseline + 1;
    let mut result = blank(width, height, baseline);
    set_cell(&mut result, body_x - 1, top, "╭", ctx.style.clone());
    draw_horizontal(&mut result, top, body_x, body.width, "─", ctx.style.clone());
    for y in top + 1..height - 1 {
        set_cell(&mut result, body_x - 1, y, "│", ctx.style.clone());
    }
    set_cell(&mut result, body_x - 2, height - 1, "╰", ctx.style.clone());
    set_cell(&mut result, body_x - 1, height - 1, "╯", ctx.style.clone());
    overlay(&mut result, &body, body_x, top + 1);
    if let Some(idx) = &index {
        overlay(&mut result, idx, 0, 0);
    }
    result
}

fn layout_scripts(
    base_node: &MathNode,
    sup_node: Option<&MathNode>,
    sub_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let keep_script = |n: &&MathNode| simple_node_text(n).is_none_or(|s| !s.is_empty());
    let superscript_node = sup_node.filter(|n| keep_script(n));
    let subscript_node = sub_node.filter(|n| keep_script(n));
    let base_is_limits_op =
        matches!(base_node, MathNode::Operator { limits: true, .. }) && ctx.display_mode;
    let base_is_brace = matches!(base_node, MathNode::Brace { .. });
    if base_is_brace || base_is_limits_op {
        return layout_over_under(base_node, superscript_node, subscript_node, ctx);
    }
    let base = layout_node(base_node, ctx);
    if ctx.compact_scripts && base.height == 1 {
        let superscript = superscript_node
            .and_then(|n| script_text(n, true, ctx.inline))
            .unwrap_or_default();
        let subscript = subscript_node
            .and_then(|n| script_text(n, false, ctx.inline))
            .unwrap_or_default();
        let sup_ok = superscript_node.is_none()
            || script_text(superscript_node.unwrap(), true, ctx.inline).is_some();
        let sub_ok = subscript_node.is_none()
            || script_text(subscript_node.unwrap(), false, ctx.inline).is_some();
        if sup_ok && sub_ok {
            return hpack(&[
                base,
                text_box(&format!("{superscript}{subscript}"), ctx.style.clone()),
            ]);
        }
    }
    let superscript = superscript_node.map(|n| layout_node(n, ctx));
    let subscript = subscript_node.map(|n| layout_node(n, ctx));
    let script_w = superscript
        .as_ref()
        .map(|b| b.width)
        .unwrap_or(0)
        .max(subscript.as_ref().map(|b| b.width).unwrap_or(0));
    let top_h = superscript.as_ref().map(|b| b.height).unwrap_or(0);
    let bottom_h = subscript.as_ref().map(|b| b.height).unwrap_or(0);
    let width = base.width + script_w;
    let height = top_h + base.height + bottom_h;
    let baseline = top_h + base.baseline;
    let mut result = blank(width, height, baseline);
    overlay(&mut result, &base, 0, top_h);
    if let Some(s) = &superscript {
        overlay(&mut result, s, base.width, 0);
    }
    if let Some(s) = &subscript {
        overlay(&mut result, s, base.width, top_h + base.height);
    }
    result
}

fn layout_over_under(
    base_node: &MathNode,
    over_node: Option<&MathNode>,
    under_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let base = layout_node(base_node, ctx);
    let over = over_node.map(|n| layout_node(n, ctx));
    let under = under_node.map(|n| layout_node(n, ctx));
    let width = base
        .width
        .max(over.as_ref().map(|b| b.width).unwrap_or(0))
        .max(under.as_ref().map(|b| b.width).unwrap_or(0));
    let over_h = over.as_ref().map(|b| b.height).unwrap_or(0);
    let height = over_h + base.height + under.as_ref().map(|b| b.height).unwrap_or(0);
    let baseline = over_h + base.baseline;
    let mut result = blank(width, height, baseline);
    if let Some(o) = &over {
        overlay(&mut result, o, (width - o.width) / 2, 0);
    }
    overlay(&mut result, &base, (width - base.width) / 2, over_h);
    if let Some(u) = &under {
        overlay(&mut result, u, (width - u.width) / 2, over_h + base.height);
    }
    result
}

fn layout_delimited(left: &str, body_node: &MathNode, right: &str, ctx: &LayoutContext) -> BoxData {
    let body = layout_node(body_node, ctx);
    let left_box = delimiter_box(left, body.height, body.baseline, true, ctx.style.clone());
    let right_box = delimiter_box(right, body.height, body.baseline, false, ctx.style.clone());
    hpack(&[left_box, body, right_box])
}

fn layout_matrix(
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

fn layout_brace(body_node: &MathNode, over: bool, ctx: &LayoutContext) -> BoxData {
    let body = layout_node(body_node, ctx);
    let width = 3.max(body.width);
    let mut result = blank(
        width,
        body.height + 1,
        body.baseline + if over { 1 } else { 0 },
    );
    let y = if over { 0 } else { body.height };
    overlay(
        &mut result,
        &body,
        (width - body.width) / 2,
        if over { 1 } else { 0 },
    );
    draw_horizontal(&mut result, y, 0, width, "─", ctx.style.clone());
    set_cell(
        &mut result,
        0,
        y,
        if over { "╭" } else { "╰" },
        ctx.style.clone(),
    );
    set_cell(
        &mut result,
        width - 1,
        y,
        if over { "╮" } else { "╯" },
        ctx.style.clone(),
    );
    set_cell(
        &mut result,
        (width - 1) / 2,
        y,
        if over { "┴" } else { "┬" },
        ctx.style.clone(),
    );
    result
}

fn layout_accent(accent: AccentKind, body_node: &MathNode, ctx: &LayoutContext) -> BoxData {
    let body = layout_node(body_node, ctx);
    if accent == AccentKind::Underline {
        let mut result = blank(body.width, body.height + 1, body.baseline);
        overlay(&mut result, &body, 0, 0);
        draw_horizontal(
            &mut result,
            body.height,
            0,
            body.width,
            "─",
            ctx.style.clone(),
        );
        return result;
    }
    let mut result = blank(body.width, body.height + 1, body.baseline + 1);
    overlay(&mut result, &body, 0, 1);
    let mark = match accent {
        AccentKind::Hat | AccentKind::Widehat => {
            if body.width == 1 {
                "^"
            } else {
                "⌢"
            }
        }
        AccentKind::Bar | AccentKind::Overline => "─",
        AccentKind::Vec => "→",
        AccentKind::Tilde => "~",
        AccentKind::Dot => "·",
        AccentKind::Ddot => "¨",
        AccentKind::Underline => unreachable!(),
    };
    if matches!(accent, AccentKind::Bar | AccentKind::Overline) {
        draw_horizontal(&mut result, 0, 0, body.width, mark, ctx.style.clone());
    } else {
        set_cell(
            &mut result,
            ((body.width - cell_width(mark)) / 2).max(0),
            0,
            mark,
            ctx.style.clone(),
        );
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

fn hpack(boxes: &[BoxData]) -> BoxData {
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

fn text_box(text: &str, style: Option<MathStyle>) -> BoxData {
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

fn blank(width: i32, height: i32, baseline: i32) -> BoxData {
    BoxData {
        width: width.max(0),
        height: height.max(1),
        baseline: baseline.max(0),
        cells: (0..height.max(1))
            .map(|_| vec![None; width.max(0) as usize])
            .collect(),
    }
}

fn overlay(target: &mut BoxData, source: &BoxData, x: i32, y: i32) {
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
fn draw_horizontal(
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
fn set_cell(b: &mut BoxData, x: i32, y: i32, ch: &str, style: Option<MathStyle>) {
    if x < 0 || y < 0 || x >= b.width || y >= b.height {
        return;
    }
    b.cells[y as usize][x as usize] = Some(MathCell {
        ch: ch.to_string(),
        style,
    });
}

fn node_role(node: &MathNode) -> Option<SymbolRole> {
    match node {
        MathNode::Symbol { role, .. } => *role,
        MathNode::Operator { .. } => Some(SymbolRole::Operator),
        MathNode::Fraction { .. } | MathNode::Root { .. } | MathNode::Matrix { .. } => {
            Some(SymbolRole::Operator)
        }
        MathNode::Scripts { base, .. } => node_role(base),
        _ => None,
    }
}
fn needs_math_space(
    previous: Option<SymbolRole>,
    current: Option<SymbolRole>,
    count: usize,
) -> bool {
    if count == 0 {
        return false;
    }
    if previous == Some(SymbolRole::Punctuation)
        || previous == Some(SymbolRole::Opening)
        || current == Some(SymbolRole::Punctuation)
        || current == Some(SymbolRole::Closing)
    {
        return false;
    }
    matches!(
        previous,
        Some(SymbolRole::Binary) | Some(SymbolRole::Relation) | Some(SymbolRole::Operator)
    ) || matches!(
        current,
        Some(SymbolRole::Binary) | Some(SymbolRole::Relation) | Some(SymbolRole::Operator)
    )
}
fn normalize_binary_role(
    role: Option<SymbolRole>,
    previous: Option<SymbolRole>,
    next: Option<SymbolRole>,
) -> Option<SymbolRole> {
    if role != Some(SymbolRole::Binary) {
        return role;
    }
    if previous.is_none()
        || matches!(
            previous,
            Some(SymbolRole::Binary)
                | Some(SymbolRole::Relation)
                | Some(SymbolRole::Operator)
                | Some(SymbolRole::Punctuation)
                | Some(SymbolRole::Opening)
        )
        || next.is_none()
        || matches!(
            next,
            Some(SymbolRole::Binary)
                | Some(SymbolRole::Relation)
                | Some(SymbolRole::Punctuation)
                | Some(SymbolRole::Closing)
        )
    {
        return Some(SymbolRole::Ordinary);
    }
    role
}
fn next_significant_role(nodes: &[MathNode], start: usize) -> Option<SymbolRole> {
    for node in nodes.iter().skip(start) {
        if matches!(node, MathNode::Space(_)) {
            continue;
        }
        return Some(node_role(node).unwrap_or(SymbolRole::Ordinary));
    }
    None
}

pub fn simple_node_text(node: &MathNode) -> Option<String> {
    match node {
        MathNode::Symbol { value, .. } | MathNode::Text(value) => Some(value.clone()),
        MathNode::Operator { value, .. } => Some(value.clone()),
        MathNode::Row(body) => {
            let mut out = String::new();
            for c in body {
                out.push_str(&simple_node_text(c)?);
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn script_text(node: &MathNode, superscript: bool, inline: bool) -> Option<String> {
    let value = simple_node_text(node)?;
    let mut result = String::new();
    for ch in value.chars() {
        let key = ch.to_string();
        let mapped = if superscript {
            SUPERSCRIPTS
                .iter()
                .chain(SUPERSCRIPTS_I.iter())
                .chain(INLINE_SUPERSCRIPTS.iter())
                .chain(INLINE_SUPERSCRIPTS2.iter())
                .filter(|(_k, _)| {
                    inline
                        || !INLINE_SUPERSCRIPTS
                            .iter()
                            .chain(INLINE_SUPERSCRIPTS2.iter())
                            .any(|(ik, _)| ik == &key.as_str())
                })
                .find(|(k, _)| *k == key.as_str())
                .map(|(_, v)| *v)
        } else {
            SUBSCRIPTS
                .iter()
                .chain(SUBSCRIPTS_MORE.iter())
                .chain(SUBSCRIPTS_X.iter())
                .chain(INLINE_SUBSCRIPTS.iter())
                .filter(|(_k, _)| {
                    inline || !INLINE_SUBSCRIPTS.iter().any(|(ik, _)| ik == &key.as_str())
                })
                .find(|(k, _)| *k == key.as_str())
                .map(|(_, v)| *v)
        };
        {
            let m = mapped?;
            result.push_str(m)
        }
    }
    Some(result)
}

fn with_variant(ctx: &LayoutContext, variant: MathVariant) -> LayoutContext {
    let mut style = ctx.style.clone().unwrap_or_default();
    match variant {
        MathVariant::Bold => style.bold = true,
        MathVariant::Italic => style.italic = true,
        _ => {}
    }
    LayoutContext {
        variant: Some(variant),
        style: Some(style),
        ..ctx.clone()
    }
}

fn apply_variant(value: &str, variant: Option<MathVariant>) -> String {
    let Some(variant) = variant else {
        return value.to_string();
    };
    match variant {
        MathVariant::Normal | MathVariant::Bold | MathVariant::Italic => value.to_string(),
        _ => {
            let exceptions: &[(&str, &str)] = match variant {
                MathVariant::DoubleStruck => &[
                    ("C", "ℂ"),
                    ("H", "ℍ"),
                    ("N", "ℕ"),
                    ("P", "ℙ"),
                    ("Q", "ℚ"),
                    ("R", "ℝ"),
                    ("Z", "ℤ"),
                ],
                MathVariant::Script => &[
                    ("B", "ℬ"),
                    ("E", "ℰ"),
                    ("F", "ℱ"),
                    ("H", "ℋ"),
                    ("I", "ℐ"),
                    ("L", "ℒ"),
                    ("M", "ℳ"),
                    ("R", "ℛ"),
                    ("e", "ℯ"),
                    ("g", "ℊ"),
                    ("o", "ℴ"),
                ],
                MathVariant::Fraktur => {
                    &[("C", "ℭ"), ("H", "ℌ"), ("I", "ℑ"), ("R", "ℜ"), ("Z", "ℨ")]
                }
                _ => &[],
            };
            let ranges: Option<(u32, u32, Option<u32>)> = match variant {
                MathVariant::DoubleStruck => Some((0x1d538, 0x1d552, Some(0x1d7d8))),
                MathVariant::Script => Some((0x1d49c, 0x1d4b6, None)),
                MathVariant::Fraktur => Some((0x1d504, 0x1d51e, None)),
                MathVariant::Sans => Some((0x1d5a0, 0x1d5ba, Some(0x1d7e2))),
                MathVariant::Monospace => Some((0x1d670, 0x1d68a, Some(0x1d7f6))),
                _ => None,
            };
            let Some((upper, lower, digit)) = ranges else {
                return value.to_string();
            };
            value
                .chars()
                .map(|ch| {
                    if let Some((_, rep)) = exceptions
                        .iter()
                        .find(|(k, _)| *k == ch.to_string().as_str())
                    {
                        return rep.to_string();
                    }
                    let code = ch as u32;
                    if (65..=90).contains(&code) {
                        char::from_u32(upper + code - 65).unwrap_or(ch).to_string()
                    } else if (97..=122).contains(&code) {
                        char::from_u32(lower + code - 97).unwrap_or(ch).to_string()
                    } else if let Some(d) = digit
                        && (48..=57).contains(&code)
                    {
                        char::from_u32(d + code - 48).unwrap_or(ch).to_string()
                    } else {
                        ch.to_string()
                    }
                })
                .collect()
        }
    }
}
