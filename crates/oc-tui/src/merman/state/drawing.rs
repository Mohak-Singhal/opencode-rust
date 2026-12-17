//! Port of upstream `state/drawing.ts`.
use super::layout::{
    StateDiagramBoxBounds as BoxBounds, expand_composite_bounds_for_feedback,
    expand_composite_bounds_for_internal_transitions, separate_external_bounds_from_composites,
    translate_state_diagram_layout,
};
use super::note::state_diagram_note_connector;
use super::options::{
    DEFAULT_STATE_ARROW_HEAD_STYLE, DEFAULT_STATE_BORDER_STYLE, normalize_state_min_state_gap,
};
use super::render_grid::StateGrid;
use super::routing::{
    RenderCell, RenderPlan, create_state_transition_junction_plans,
    create_state_transition_render_plans, measure_state_transition_label,
};
use super::search::create_state_search_budget;
use super::types::*;
use super::visible_model::{
    StateVisibleDiagram, is_hidden_composite_marker, prepare_visible_state_diagram,
};
use crate::merman::core::canvas::{
    DiagramCanvas, DiagramCanvasCell, DiagramCanvasSizeError, DiagramCanvasTextOptions,
};
use crate::merman::core::drawing::{
    BORDER_DOUBLE, BorderCharacters, BorderStyle, CornerStyle, LineStyle, diagram_line_glyph,
    draw_diagram_frame, fill_diagram_frame_interior, merge_diagram_line_glyph,
};
use crate::merman::core::geometry::{
    DiagramPoint, Direction, direction_between, orthogonal_path_points,
};
use crate::merman::core::text::diagram_text_width;
use std::collections::HashMap;
pub struct StateDrawing {
    pub grid: StateGrid,
    pub diagram: StateVisibleDiagram,
    pub layout: super::layout::StateDiagramLayout,
    pub transition_plans: Vec<RenderPlan>,
}
fn merge_state_cell(
    existing: &DiagramCanvasCell<StateCellStyle, ()>,
    incoming: &DiagramCanvasCell<StateCellStyle, ()>,
) -> DiagramCanvasCell<StateCellStyle, ()> {
    let is_trans = |c: &DiagramCanvasCell<StateCellStyle, ()>| {
        matches!(
            c.style,
            Some(StateCellStyle::Transition) | Some(StateCellStyle::StateDepartureRamp(_))
        )
    };
    if is_trans(existing) && is_trans(incoming) {
        let mut m = incoming.clone();
        m.char = merge_diagram_line_glyph(&existing.char, &incoming.char, CornerStyle::Rounded)
            .unwrap_or_else(|| incoming.char.clone());
        m
    } else {
        incoming.clone()
    }
}
fn make_grid(w: i32, h: i32) -> Result<StateGrid, DiagramCanvasSizeError> {
    DiagramCanvas::with_merge(w, h, Box::new(merge_state_cell))
}
fn set_cell(grid: &mut StateGrid, x: i32, y: i32, ch: &str, style: Option<StateCellStyle>) {
    grid.set_cell(x, y, ch, style, ());
}
fn set_text(grid: &mut StateGrid, x: i32, y: i32, text: &str, style: Option<StateCellStyle>) {
    grid.set_text_meta(x, y, text, style, ());
}
fn draw_box(
    grid: &mut StateGrid,
    state: &StateDiagramState,
    bounds: &BoxBounds,
    lines: &[String],
    border_style: BorderStyle,
) {
    if is_hidden_composite_marker(Some(state)) {
        return;
    }
    if state.kind != StateKind::State {
        let style = match state.kind {
            StateKind::Start => StateCellStyle::Start,
            StateKind::End => StateCellStyle::End,
            StateKind::Choice => StateCellStyle::Choice,
            _ => StateCellStyle::State,
        };
        set_cell(grid, bounds.left, bounds.top, &state.label, Some(style));
        return;
    }
    let rect = bounds.rect();
    fill_diagram_frame_interior(&rect, |x, y| {
        set_cell(grid, x, y, " ", Some(StateCellStyle::State))
    });
    draw_diagram_frame(&rect, border_style.chars(), |x, y, ch| {
        set_cell(grid, x, y, ch, Some(StateCellStyle::StateBorder))
    });
    for (i, line) in lines.iter().enumerate() {
        set_text(
            grid,
            bounds.left + 2,
            bounds.top + 1 + i as i32,
            line,
            Some(StateCellStyle::State),
        );
    }
}
fn draw_container_frame_with(
    grid: &mut StateGrid,
    bounds: &BoxBounds,
    label: &str,
    style: StateCellStyle,
    chars: BorderCharacters,
) {
    let rect = bounds.rect();
    draw_diagram_frame(&rect, chars, |x, y, ch| {
        set_cell(grid, x, y, ch, Some(style))
    });
    if !label.is_empty() {
        set_text(
            grid,
            bounds.left + 2,
            bounds.top,
            &format!(" {label} "),
            Some(style),
        );
    }
}
fn draw_container_label(
    grid: &mut StateGrid,
    bounds: &BoxBounds,
    label: &str,
    style: StateCellStyle,
) {
    if !label.is_empty() {
        set_text(
            grid,
            bounds.left + 2,
            bounds.top,
            &format!(" {label} "),
            Some(style),
        );
    }
}
fn note_glyph(dirs: &std::collections::HashSet<Direction>) -> &'static str {
    // BorderChars.double equivalents (upstream noteConnectorGlyph).
    let (up, down, left, right) = (
        dirs.contains(&Direction::Up),
        dirs.contains(&Direction::Down),
        dirs.contains(&Direction::Left),
        dirs.contains(&Direction::Right),
    );
    match (up, down, left, right) {
        (true, true, true, true) => "╬",
        (true, true, true, false) => "╣",
        (true, true, false, true) => "╠",
        (false, true, true, true) => "╦",
        (true, false, true, true) => "╩",
        (true, false, false, true) => "╚",
        (true, false, true, false) => "╝",
        (false, true, false, true) => "╔",
        (false, true, true, false) => "╗",
        (true, true, _, _) => "║",
        _ => "═",
    }
}
fn draw_note(
    grid: &mut StateGrid,
    bounds: &super::layout::StateDiagramNoteBounds,
    target: &BoxBounds,
) {
    let conn = state_diagram_note_connector(
        &super::note::NoteBounds {
            left: bounds.left,
            top: bounds.top,
            width: bounds.width,
            height: bounds.height,
            center_y: bounds.center_y,
            note: bounds.note.clone(),
            connector: bounds.connector.clone(),
        },
        &super::note::TargetBounds {
            left: target.left,
            top: target.top,
            width: target.width,
            height: target.height,
            center_y: target.center_y,
        },
    );
    let points = orthogonal_path_points(&conn.points);
    for (index, point) in points.iter().enumerate() {
        let mut dirs = std::collections::HashSet::new();
        if let Some(prev) = points.get(index.wrapping_sub(1)).filter(|_| index > 0)
            && let Some(d) = direction_between(*point, *prev)
        {
            dirs.insert(d);
        }
        if let Some(next) = points.get(index + 1)
            && let Some(d) = direction_between(*point, *next)
        {
            dirs.insert(d);
        }
        let dist_from_note = points.len() as i32 - index as i32 - 1;
        let style = if dist_from_note < 3 {
            StateCellStyle::NoteConnectorRamp(3 - dist_from_note)
        } else {
            StateCellStyle::NoteConnector
        };
        set_cell(grid, point.x, point.y, note_glyph(&dirs), Some(style));
    }
    draw_container_frame_with(
        grid,
        &bounds.rect().to_bounds(&bounds.id),
        "",
        StateCellStyle::NoteBorder,
        BORDER_DOUBLE,
    );
    let right = bounds.note.position == NotePositionSide::Right;
    set_cell(
        grid,
        if right {
            bounds.left
        } else {
            bounds.left + bounds.width - 1
        },
        conn.connector_y,
        if right { "╣" } else { "╠" },
        Some(StateCellStyle::NoteBorder),
    );
    for (i, line) in bounds.lines.iter().enumerate() {
        set_text(
            grid,
            bounds.left + 2,
            bounds.top + 1 + i as i32,
            line,
            Some(StateCellStyle::NoteText),
        );
    }
}
trait ToBounds {
    fn to_bounds(&self, id: &str) -> BoxBounds;
}
impl ToBounds for crate::merman::core::geometry::DiagramBounds {
    fn to_bounds(&self, id: &str) -> BoxBounds {
        BoxBounds {
            id: id.to_string(),
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            center_x: self.center_x,
            center_y: self.center_y,
        }
    }
}
fn draw_transition_plan(
    grid: &mut StateGrid,
    plan: &RenderPlan,
    arrow_style: StateArrowHeadStyle,
    ramp_departure: bool,
) {
    let mut departure: HashMap<String, StateCellStyle> = HashMap::new();
    if ramp_departure {
        for (i, p) in plan.path.iter().take(3).enumerate() {
            departure.insert(
                format!("{}:{}", p.x, p.y),
                StateCellStyle::StateDepartureRamp(i as i32 + 1),
            );
        }
    }
    for cell in &plan.cells {
        let (ch, style) = match cell {
            RenderCell::Char { ch, .. } => (
                ch.clone(),
                departure
                    .get(&format!("{}:{}", cell.x(), cell.y()))
                    .copied(),
            ),
            RenderCell::Arrow { direction, .. } => (
                crate::merman::core::drawing::diagram_arrow_head(
                    *direction,
                    match arrow_style {
                        StateArrowHeadStyle::Filled => {
                            crate::merman::core::drawing::ArrowHeadStyle::Filled
                        }
                        StateArrowHeadStyle::Line => {
                            crate::merman::core::drawing::ArrowHeadStyle::Line
                        }
                    },
                )
                .to_string(),
                departure
                    .get(&format!("{}:{}", cell.x(), cell.y()))
                    .copied(),
            ),
        };
        let style = style.unwrap_or(StateCellStyle::Transition);
        set_cell(grid, cell.x(), cell.y(), &ch, Some(style));
    }
    if let Some(label) = &plan.label {
        for (i, line) in label.lines.iter().enumerate() {
            let y = label.y + i as i32;
            let left_x = label.x - crate::merman::core::text::DIAGRAM_LABEL_PADDING_X;
            if grid.get_cell(left_x, y).is_some_and(|c| c.char == " ") {
                set_cell(grid, left_x, y, " ", Some(StateCellStyle::Label));
            }
            set_text(grid, label.x, y, line, Some(StateCellStyle::Label));
            let right_x = label.x
                + diagram_text_width(line)
                + crate::merman::core::text::DIAGRAM_LABEL_PADDING_X
                - 1;
            if grid.get_cell(right_x, y).is_some_and(|c| c.char == " ") {
                set_cell(grid, right_x, y, " ", Some(StateCellStyle::Label));
            }
        }
    }
}
fn draw_junction_plans(
    grid: &mut StateGrid,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    plans: &[RenderPlan],
) {
    for plan in create_state_transition_junction_plans(diagram, bounds, plans) {
        let style = if plan.is_choice {
            StateCellStyle::Choice
        } else {
            StateCellStyle::Transition
        };
        let ch = if plan.is_choice {
            "◆".to_string()
        } else {
            diagram_line_glyph(&plan.connections, CornerStyle::Rounded, LineStyle::Single)
                .to_string()
        };
        set_cell(grid, plan.bounds.left, plan.bounds.top, &ch, Some(style));
    }
}
fn translate_plans(plans: &[RenderPlan], dx: i32, dy: i32) -> Vec<RenderPlan> {
    plans
        .iter()
        .map(|p| {
            let mut np = p.clone();
            for c in np.cells.iter_mut() {
                match c {
                    RenderCell::Char { x, y, .. } => {
                        *x += dx;
                        *y += dy;
                    }
                    RenderCell::Arrow { x, y, .. } => {
                        *x += dx;
                        *y += dy;
                    }
                }
            }
            for pt in np.path.iter_mut() {
                pt.x += dx;
                pt.y += dy;
            }
            if let Some(l) = &mut np.label {
                l.x += dx;
                l.y += dy;
            }
            np
        })
        .collect()
}
pub fn draw_state_diagram_grid(
    src: &StateDiagram,
    options: &StateDiagramRenderOptions,
) -> Result<StateGrid, String> {
    Ok(create_state_diagram_drawing(src, options)?.grid)
}
pub fn create_state_diagram_drawing(
    src: &StateDiagram,
    options: &StateDiagramRenderOptions,
) -> Result<StateDrawing, String> {
    let direction = options.direction.unwrap_or(src.direction);
    if !matches!(direction, StateDirection::Lr | StateDirection::Rl) {
        return create_with_direction(src, options, direction);
    }
    let Some(max_w) = options.layout_max_width else {
        return create_with_direction(src, options, direction);
    };
    let fallback_direction = if direction == StateDirection::Rl {
        StateDirection::Bt
    } else {
        StateDirection::Tb
    };
    let max_width = max_w.max(1);
    let drawing = match create_with_direction(src, options, direction) {
        Ok(d) => Some(d),
        Err(e) if e.contains("canvas") => None,
        Err(e) => return Err(e),
    };
    let Some(drawing) = drawing else {
        return create_with_direction(src, options, fallback_direction);
    };
    let size = drawing.grid.get_text_size(DiagramCanvasTextOptions {
        trim_top: true,
        trim_bottom: true,
    });
    if size.width <= max_width {
        return Ok(drawing);
    }
    let fallback = create_with_direction(src, options, fallback_direction)?;
    let fsize = fallback.grid.get_text_size(DiagramCanvasTextOptions {
        trim_top: true,
        trim_bottom: true,
    });
    if fsize.width >= size.width {
        Ok(drawing)
    } else {
        Ok(fallback)
    }
}
mod split1;
pub(crate) use split1::create_with_direction;
