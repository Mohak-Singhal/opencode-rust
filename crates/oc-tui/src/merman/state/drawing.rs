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
    BORDER_DOUBLE, BorderCharacters, BorderStyle, CornerStyle, LineStyle, diagram_arrow_head,
    diagram_line_glyph, draw_diagram_frame, fill_diagram_frame_interior, merge_diagram_line_glyph,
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

fn draw_container_frame(
    grid: &mut StateGrid,
    bounds: &BoxBounds,
    label: &str,
    style: StateCellStyle,
) {
    draw_container_frame_with(
        grid,
        bounds,
        label,
        style,
        crate::merman::core::drawing::BORDER_ROUNDED,
    );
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
        if let Some(prev) = points.get(index.wrapping_sub(1)).filter(|_| index > 0) {
            if let Some(d) = direction_between(*point, *prev) {
                dirs.insert(d);
            }
        }
        if let Some(next) = points.get(index + 1) {
            if let Some(d) = direction_between(*point, *next) {
                dirs.insert(d);
            }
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
        &bounds.rect().into_bounds(&bounds.id),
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

trait IntoBounds {
    fn into_bounds(&self, id: &str) -> BoxBounds;
}
impl IntoBounds for crate::merman::core::geometry::DiagramBounds {
    fn into_bounds(&self, id: &str) -> BoxBounds {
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

fn create_with_direction(
    src: &StateDiagram,
    options: &StateDiagramRenderOptions,
    direction: StateDirection,
) -> Result<StateDrawing, String> {
    let mut diagram_src = src.clone();
    diagram_src.direction = direction;
    let diagram = prepare_visible_state_diagram(&diagram_src);
    let border_style = options.border_style.unwrap_or(DEFAULT_STATE_BORDER_STYLE);
    let arrow_style = options
        .arrow_head_style
        .unwrap_or(DEFAULT_STATE_ARROW_HEAD_STYLE);
    let min_gap = normalize_state_min_state_gap(options.min_state_gap);
    let mut budget = create_state_search_budget();
    let mut layout = super::layout::create_state_diagram_layout(
        &diagram_src,
        &super::layout::StateDiagramLayoutOptions {
            min_state_gap: min_gap,
            search_budget: Some(budget),
        },
    )?;
    // Note: upstream lays out the *visible* diagram; our parse-level layout uses the source
    // diagram (same states minus hidden markers after collapse). Re-run on visible states:
    let visible_as_source = StateDiagram {
        direction: diagram.direction,
        states: diagram.states.clone(),
        transitions: diagram.transitions.clone(),
        composites: diagram.composites.clone(),
        notes: diagram.notes.clone(),
    };
    layout = super::layout::create_state_diagram_layout(
        &visible_as_source,
        &super::layout::StateDiagramLayoutOptions {
            min_state_gap: min_gap,
            search_budget: Some(budget),
        },
    )?;
    let bounds = &layout.bounds;
    let mut all_bounds: Vec<BoxBounds> = bounds.values().cloned().collect();
    all_bounds.extend(
        layout
            .note_bounds
            .iter()
            .map(|n| n.rect().into_bounds(&n.id)),
    );
    let max_y0 = all_bounds
        .iter()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    let feedback_lane_y = max_y0 + 3;
    let feedback_top_y = all_bounds.iter().map(|b| b.top).min().unwrap_or(0).min(0) - 3;
    let mut composite_bounds = layout.composite_bounds.clone();
    expand_composite_bounds_for_feedback(
        &visible_as_source,
        bounds,
        &mut composite_bounds,
        feedback_lane_y,
    );
    layout.composite_bounds = composite_bounds;
    let separation_attempts = diagram.states.len() + diagram.composites.len() + 1;
    let mut transition_plans: Vec<RenderPlan> = Vec::new();
    for attempt in 0..separation_attempts {
        transition_plans = create_state_transition_render_plans(
            &diagram,
            &layout.bounds,
            feedback_lane_y,
            Some(feedback_top_y),
            &layout.note_bounds,
            true,
            &mut budget,
        )?;
        let mut cb = layout.composite_bounds.clone();
        expand_composite_bounds_for_internal_transitions(
            &visible_as_source,
            &mut cb,
            &transition_plans,
        );
        layout.composite_bounds = cb;
        if !separate_external_bounds_from_composites(&visible_as_source, &mut layout) {
            break;
        }
        if attempt == separation_attempts - 1 {
            return Err("State composite separation did not converge".to_string());
        }
    }
    // Content bounds / translation (upstream drawing.ts).
    let connector_points: Vec<DiagramPoint> = layout
        .note_bounds
        .iter()
        .flat_map(|b| {
            b.connector
                .as_ref()
                .map(|c| c.points.clone())
                .unwrap_or_default()
        })
        .collect();
    let mut content_left = 0i32.min(layout.bounds.values().map(|b| b.left).min().unwrap_or(0));
    let mut content_top = 0i32.min(layout.bounds.values().map(|b| b.top).min().unwrap_or(0));
    for nb in &layout.note_bounds {
        content_left = content_left.min(nb.left);
        content_top = content_top.min(nb.top);
    }
    for p in &connector_points {
        content_left = content_left.min(p.x);
        content_top = content_top.min(p.y);
    }
    for plan in &transition_plans {
        for c in &plan.cells {
            content_left = content_left.min(c.x());
            content_top = content_top.min(c.y());
        }
        if let Some(l) = &plan.label {
            content_left =
                content_left.min(l.x - crate::merman::core::text::DIAGRAM_LABEL_PADDING_X);
            content_top = content_top.min(l.y);
        }
    }
    if content_left < 0 || content_top < 0 {
        translate_state_diagram_layout(&mut layout, -content_left, -content_top);
        transition_plans = translate_plans(&transition_plans, -content_left, -content_top);
    }
    let translated_connector: Vec<DiagramPoint> = layout
        .note_bounds
        .iter()
        .flat_map(|b| {
            b.connector
                .as_ref()
                .map(|c| c.points.clone())
                .unwrap_or_default()
        })
        .collect();
    let mut max_x = layout
        .bounds
        .values()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0);
    let mut max_y = layout
        .bounds
        .values()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    for nb in &layout.note_bounds {
        max_x = max_x.max(nb.left + nb.width);
        max_y = max_y.max(nb.top + nb.height);
    }
    for p in &translated_connector {
        max_x = max_x.max(p.x + 1);
        max_y = max_y.max(p.y + 1);
    }
    let label_sizes: Vec<(Vec<String>, i32, i32)> = diagram
        .transitions
        .iter()
        .map(|t| measure_state_transition_label(&t.label))
        .collect();
    let max_label_w = label_sizes.iter().map(|s| s.1).max().unwrap_or(0).max(0);
    let max_label_h = label_sizes.iter().map(|s| s.2).max().unwrap_or(0).max(0);
    let mut transition_right = max_x;
    let mut transition_bottom = max_y;
    for plan in &transition_plans {
        for c in &plan.cells {
            transition_right = transition_right.max(c.x() + 1);
            transition_bottom = transition_bottom.max(c.y() + 1);
        }
        if let Some(l) = &plan.label {
            let (_, w, _) = measure_state_transition_label(&plan.route.base.transition.label);
            transition_right =
                transition_right.max(l.x + w + crate::merman::core::text::DIAGRAM_LABEL_PADDING_X);
            transition_bottom = transition_bottom.max(l.y + l.lines.len() as i32);
        }
    }
    let grid_w = (max_x + (24).max(max_label_w + 4)).max(transition_right + 2);
    let grid_h = (max_y + 8 + max_label_h).max(transition_bottom + 2);
    let mut grid = make_grid(grid_w, grid_h).map_err(|e| e.to_string())?;
    for comp in &diagram.composites {
        if let Some(b) = layout.composite_bounds.get(&comp.id) {
            draw_container_frame_with(
                &mut grid,
                b,
                &comp.label,
                StateCellStyle::Composite,
                border_style.chars(),
            );
        }
    }
    for state in &diagram.states {
        let (Some(bound), Some(size)) = (layout.bounds.get(&state.id), layout.sizes.get(&state.id))
        else {
            continue;
        };
        draw_box(&mut grid, state, bound, &size.lines.clone(), border_style);
    }
    let states_by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    for plan in &transition_plans {
        let ramp = states_by_id
            .get(&plan.route.base.transition.from)
            .is_some_and(|s| s.kind == StateKind::State);
        draw_transition_plan(&mut grid, plan, arrow_style, ramp);
    }
    draw_junction_plans(&mut grid, &diagram, &layout.bounds, &transition_plans);
    for comp in &diagram.composites {
        if let Some(b) = layout.composite_bounds.get(&comp.id) {
            draw_container_label(&mut grid, b, &comp.label, StateCellStyle::CompositeLabel);
        }
    }
    for nb in &layout.note_bounds {
        if let Some(target) = layout.bounds.get(&nb.note.target) {
            draw_note(&mut grid, nb, target);
        }
    }
    Ok(StateDrawing {
        grid,
        diagram,
        layout,
        transition_plans,
    })
}
