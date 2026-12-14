//! Port of upstream `sequence/drawing.ts`.
use super::options::DEFAULT_FRAGMENT_BORDER_STYLE;
use super::placement::{
    SequenceGroupPlacement, SequenceHorizontalBounds, SequenceStepPlacement,
    create_sequence_placement_plan,
};
use super::render_grid::SequenceGrid;
use super::types::{
    MessageStyleKind, SequenceArrowHead, SequenceCellStyle, SequenceDiagram,
    SequenceDiagramRenderOptions, SequenceMessageStyle,
};
use crate::merman::core::canvas::DiagramCanvas;
use crate::merman::core::drawing::{BORDER_ROUNDED, BorderStyle};
use crate::merman::core::text::diagram_text_width;

fn border_for(style: BorderStyle) -> crate::merman::core::drawing::BorderCharacters {
    style.chars()
}

fn centered_start(center: i32, text: &str) -> i32 {
    center - diagram_text_width(text) / 2
}

fn arrow_head_char(head: Option<SequenceArrowHead>, dir: i32) -> &'static str {
    match head {
        Some(SequenceArrowHead::Open) => {
            if dir == 1 {
                ">"
            } else {
                "<"
            }
        }
        Some(SequenceArrowHead::Cross) => "✕",
        Some(SequenceArrowHead::Async) => {
            if dir == 1 {
                ")"
            } else {
                "("
            }
        }
        None => {
            if dir == 1 {
                "►"
            } else {
                "◄"
            }
        }
    }
}

fn set_cell(grid: &mut SequenceGrid, x: i32, y: i32, ch: &str, style: Option<SequenceCellStyle>) {
    grid.set_cell(x, y, ch, style, ());
}
fn set_text(grid: &mut SequenceGrid, x: i32, y: i32, text: &str, style: Option<SequenceCellStyle>) {
    grid.set_text_meta(x.max(0), y, text, style, ());
}

fn set_arrow_departure_fade(
    grid: &mut SequenceGrid,
    x: i32,
    y: i32,
    dir: i32,
    style: MessageStyleKind,
) {
    let border = BORDER_ROUNDED;
    let fade1 = match style {
        MessageStyleKind::Request => SequenceCellStyle::RequestFade(1),
        MessageStyleKind::Response => SequenceCellStyle::ResponseFade(1),
    };
    set_cell(
        grid,
        x,
        y,
        if dir == 1 {
            border.left_t
        } else {
            border.right_t
        },
        Some(fade1),
    );
    for step in 2..=5 {
        let fade = match style {
            MessageStyleKind::Request => SequenceCellStyle::RequestFade(step),
            MessageStyleKind::Response => SequenceCellStyle::ResponseFade(step),
        };
        set_cell(grid, x + dir * (step - 1), y, border.horizontal, Some(fade));
    }
}

fn set_group_vertical(grid: &mut SequenceGrid, x: i32, y: i32) {
    let existing = grid.get_cell(x, y).map(|c| c.char.clone());
    let ch = match existing.as_deref() {
        None | Some(" ") | Some("│") => Some("│"),
        _ => None,
    };
    if let Some(ch) = ch {
        set_cell(grid, x, y, ch, Some(SequenceCellStyle::Group));
    }
}

fn render_groups(grid: &mut SequenceGrid, groups: &[SequenceGroupPlacement], bottom_y: i32) {
    let border = BORDER_ROUNDED;
    for b in groups {
        for x in b.left_x..=b.right_x {
            set_cell(
                grid,
                x,
                0,
                border.horizontal,
                Some(SequenceCellStyle::Group),
            );
            set_cell(
                grid,
                x,
                bottom_y,
                border.horizontal,
                Some(SequenceCellStyle::Group),
            );
        }
        set_cell(
            grid,
            b.left_x,
            0,
            border.top_left,
            Some(SequenceCellStyle::Group),
        );
        set_cell(
            grid,
            b.right_x,
            0,
            border.top_right,
            Some(SequenceCellStyle::Group),
        );
        set_cell(
            grid,
            b.left_x,
            bottom_y,
            border.bottom_left,
            Some(SequenceCellStyle::Group),
        );
        set_cell(
            grid,
            b.right_x,
            bottom_y,
            border.bottom_right,
            Some(SequenceCellStyle::Group),
        );
        for y in 1..bottom_y {
            set_group_vertical(grid, b.left_x, y);
            set_group_vertical(grid, b.right_x, y);
        }
        if !b.label_text.is_empty() {
            set_text(
                grid,
                b.left_x + 2,
                0,
                &b.label_text,
                Some(SequenceCellStyle::Group),
            );
        }
    }
}

fn draw_fragment_walls(
    grid: &mut SequenceGrid,
    bounds: &SequenceHorizontalBounds,
    start_y: i32,
    end_y: i32,
    border_style: BorderStyle,
) {
    if end_y < start_y {
        return;
    }
    let border = border_for(border_style);
    for y in start_y..=end_y {
        set_cell(
            grid,
            bounds.left_x,
            y,
            border.vertical,
            Some(SequenceCellStyle::Fragment),
        );
        set_cell(
            grid,
            bounds.right_x,
            y,
            border.vertical,
            Some(SequenceCellStyle::Fragment),
        );
    }
}

fn render_fragment(
    grid: &mut SequenceGrid,
    y: i32,
    bounds: &SequenceHorizontalBounds,
    kind: super::types::FragmentKind,
    label: &str,
    border_style: BorderStyle,
) {
    let border = border_for(border_style);
    use super::types::FragmentKind;
    let (lc, rc) = match kind {
        FragmentKind::Alt | FragmentKind::Loop => (border.top_left, border.top_right),
        FragmentKind::Else => (border.left_t, border.right_t),
        FragmentKind::End => (border.bottom_left, border.bottom_right),
    };
    for x in bounds.left_x..=bounds.right_x {
        set_cell(
            grid,
            x,
            y,
            border.horizontal,
            Some(SequenceCellStyle::Fragment),
        );
    }
    set_cell(
        grid,
        bounds.left_x,
        y,
        lc,
        Some(SequenceCellStyle::Fragment),
    );
    set_cell(
        grid,
        bounds.right_x,
        y,
        rc,
        Some(SequenceCellStyle::Fragment),
    );
    if !label.is_empty() {
        set_text(
            grid,
            bounds.left_x + 2,
            y,
            label,
            Some(SequenceCellStyle::FragmentLabel),
        );
    }
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
fn render_self_message(
    grid: &mut SequenceGrid,
    center_x: i32,
    right_x: i32,
    top_row: i32,
    bottom_row: i32,
    label_lines: &[String],
    head: Option<SequenceArrowHead>,
    style: MessageStyleKind,
) {
    let border = BORDER_ROUNDED;
    let cell_style = match style {
        MessageStyleKind::Request => SequenceCellStyle::Request,
        MessageStyleKind::Response => SequenceCellStyle::Response,
    };
    set_arrow_departure_fade(grid, center_x, top_row, 1, style);
    for x in center_x + 5..right_x {
        set_cell(grid, x, top_row, border.horizontal, Some(cell_style));
    }
    set_cell(grid, right_x, top_row, border.top_right, Some(cell_style));
    for (li, line) in label_lines.iter().enumerate() {
        let y = top_row + li as i32 + 1;
        set_cell(
            grid,
            center_x,
            y,
            border.vertical,
            Some(SequenceCellStyle::Lifeline),
        );
        set_text(grid, center_x + 2, y, line, Some(cell_style));
        set_cell(grid, right_x, y, border.vertical, Some(cell_style));
    }
    for x in center_x + 1..right_x {
        set_cell(grid, x, bottom_row, border.horizontal, Some(cell_style));
    }
    let head_x = if head.is_none() {
        center_x
    } else {
        center_x + 1
    };
    set_cell(
        grid,
        head_x,
        bottom_row,
        arrow_head_char(head, -1),
        Some(cell_style),
    );
    set_cell(
        grid,
        right_x,
        bottom_row,
        border.bottom_right,
        Some(cell_style),
    );
}

pub fn draw_sequence_diagram_grid(
    diagram: &SequenceDiagram,
    options: &SequenceDiagramRenderOptions,
) -> Result<SequenceGrid, crate::merman::core::canvas::DiagramCanvasSizeError> {
    let plan = create_sequence_placement_plan(diagram, options);
    if plan.width == 0 || plan.height == 0 {
        return DiagramCanvas::new(0, 0);
    }
    let fragment_border = options
        .fragment_border_style
        .unwrap_or(DEFAULT_FRAGMENT_BORDER_STYLE);
    let mut grid = DiagramCanvas::new(plan.width, plan.height)?;
    if !plan.groups.is_empty() {
        render_groups(&mut grid, &plan.groups, plan.height - 1);
    }
    let border = BORDER_ROUNDED;
    for p in &plan.participants {
        let center = p.center_x;
        if options.compact {
            for (i, line) in p.label_lines.iter().enumerate() {
                set_text(
                    &mut grid,
                    centered_start(center, line),
                    plan.rows.participant_header_y + i as i32,
                    line,
                    Some(SequenceCellStyle::Participant),
                );
            }
        } else {
            for (i, line) in p.label_lines.iter().enumerate() {
                set_text(
                    &mut grid,
                    centered_start(center, line),
                    plan.rows.participant_header_top_y + i as i32,
                    line,
                    Some(SequenceCellStyle::Participant),
                );
            }
            for x in p.header_left_x..=p.header_right_x {
                set_cell(
                    &mut grid,
                    x,
                    plan.rows.participant_rule_y,
                    border.horizontal,
                    Some(SequenceCellStyle::Participant),
                );
            }
            set_cell(
                &mut grid,
                center,
                plan.rows.participant_rule_y,
                border.top_t,
                Some(SequenceCellStyle::Participant),
            );
        }
        for y in plan.rows.lifeline_start_y..=plan.rows.lifeline_end_y {
            let dist = y - plan.rows.lifeline_start_y;
            let style = if !options.compact && dist < 3 {
                SequenceCellStyle::LifelineRamp(dist + 1)
            } else {
                SequenceCellStyle::Lifeline
            };
            set_cell(&mut grid, center, y, border.vertical, Some(style));
        }
    }
    for step in &plan.steps {
        match step {
            SequenceStepPlacement::Note {
                text_lines,
                text_x,
                text_y,
                ..
            } => {
                for (i, line) in text_lines.iter().enumerate() {
                    set_text(
                        &mut grid,
                        *text_x,
                        text_y + i as i32,
                        line,
                        Some(SequenceCellStyle::NoteBadge),
                    );
                }
            }
            SequenceStepPlacement::Fragment {
                fragment,
                label_text,
                bounds,
                y,
                walls_before,
            } => {
                if let Some(w) = walls_before {
                    draw_fragment_walls(&mut grid, &w.bounds, w.start_y, w.end_y, fragment_border);
                }
                render_fragment(
                    &mut grid,
                    *y,
                    bounds,
                    fragment.kind,
                    label_text,
                    fragment_border,
                );
            }
            SequenceStepPlacement::Message {
                message,
                label_lines,
                label_x,
                label_y,
                arrow_y,
                from_x,
                left_x,
                right_x,
                head_x,
                direction,
                inline_label,
                to_x: _,
            } => {
                let mstyle = if message.style == SequenceMessageStyle::Dashed {
                    MessageStyleKind::Response
                } else {
                    MessageStyleKind::Request
                };
                let cell_style = match mstyle {
                    MessageStyleKind::Request => SequenceCellStyle::Request,
                    MessageStyleKind::Response => SequenceCellStyle::Response,
                };
                if inline_label.is_none() {
                    for (i, line) in label_lines.iter().enumerate() {
                        set_text(
                            &mut grid,
                            *label_x,
                            label_y + i as i32,
                            line,
                            Some(cell_style),
                        );
                    }
                }
                for x in left_x + 1..*right_x {
                    set_cell(&mut grid, x, *arrow_y, border.horizontal, Some(cell_style));
                }
                set_arrow_departure_fade(&mut grid, *from_x, *arrow_y, *direction, mstyle);
                set_cell(
                    &mut grid,
                    *head_x,
                    *arrow_y,
                    arrow_head_char(message.head, *direction),
                    Some(cell_style),
                );
                if let Some(il) = inline_label {
                    set_text(&mut grid, *label_x, *label_y, il, Some(cell_style));
                }
            }
            SequenceStepPlacement::SelfMessage {
                message,
                label_lines,
                center_x,
                right_x,
                top_y,
                bottom_y,
            } => {
                let mstyle = if message.style == SequenceMessageStyle::Dashed {
                    MessageStyleKind::Response
                } else {
                    MessageStyleKind::Request
                };
                render_self_message(
                    &mut grid,
                    *center_x,
                    *right_x,
                    *top_y,
                    *bottom_y,
                    label_lines,
                    message.head,
                    mstyle,
                );
            }
        }
    }
    for act in &plan.activations {
        for y in act.start_y..=act.end_y {
            if grid
                .get_cell(act.center_x, y)
                .is_some_and(|c| c.char == "│")
            {
                set_cell(
                    &mut grid,
                    act.center_x,
                    y,
                    "┃",
                    Some(SequenceCellStyle::Lifeline),
                );
            }
        }
    }
    Ok(grid)
}
