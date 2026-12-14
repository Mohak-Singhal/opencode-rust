//! Render plans from routes, and body-safe rerouting around unrelated state boxes.

use super::builder::{
    Builder, ROUNDED, add_bottom_lane, add_horizontal_forward, add_self_transition,
    add_side_parallel, add_top_feedback, add_vertical, add_vertical_elbow,
};
use super::planning::{innermost_common_composite, path_claim};
use super::{RenderCell, RenderPlan, RouteKind, RoutePlan};
use crate::merman::core::drawing::{CornerStyle, LineStyle, diagram_line_glyph};
use crate::merman::core::geometry::{DiagramPoint, Direction, orthogonal_path_points};
use crate::merman::core::spatial::SpatialRole;
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;
use crate::merman::state::note::state_diagram_note_connector;
use crate::merman::state::search::{
    StateSearchBudget, StateSearchSpace, find_state_manhattan_path,
};
use crate::merman::state::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use std::collections::HashSet;

pub(super) fn create_render_plan(route: RoutePlan) -> RenderPlan {
    let kind = route.kind.clone();
    let mut b = Builder {
        route,
        cells: vec![],
        path: vec![],
        label: None,
    };
    match kind {
        RouteKind::SelfLane { lane } => add_self_transition(&mut b, lane),
        RouteKind::HorizontalForward { left_to_right } => {
            add_horizontal_forward(&mut b, left_to_right)
        }
        RouteKind::BottomFeedback { rail_y, approach_x }
        | RouteKind::BottomParallel { rail_y, approach_x } => {
            add_bottom_lane(&mut b, rail_y, approach_x)
        }
        RouteKind::TopFeedback { rail_y } => add_top_feedback(&mut b, rail_y),
        RouteKind::VerticalElbow {
            has_reverse,
            offset_connector,
        } => add_vertical_elbow(&mut b, has_reverse, offset_connector),
        RouteKind::Vertical => add_vertical(&mut b),
        RouteKind::SideParallel {
            rail_x,
            target_approach,
        } => add_side_parallel(&mut b, rail_x, target_approach),
    }
    RenderPlan {
        route: b.route,
        cells: b.cells,
        path: b.path,
        label: b.label,
        path_repaired: false,
    }
}

// ---------- Body-safe repair + label placement ----------

fn point_inside(p: DiagramPoint, b: &crate::merman::core::geometry::DiagramBounds) -> bool {
    p.x >= b.left && p.x < b.left + b.width && p.y >= b.top && p.y < b.top + b.height
}

fn route_intersects_unrelated(
    plan: &RenderPlan,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
) -> bool {
    for s in &diagram.states {
        if s.id == plan.route.base.transition.from
            || s.id == plan.route.base.transition.to
            || is_hidden_composite_marker(Some(s))
        {
            continue;
        }
        if let Some(b) = bounds.get(&s.id)
            && plan.path.iter().any(|p| point_inside(*p, &b.rect()))
        {
            return true;
        }
    }
    for nb in note_bounds {
        let nb_rect = nb.rect();
        if plan.path.iter().any(|p| point_inside(*p, &nb_rect)) {
            return true;
        }
        let Some(target) = bounds.get(&nb.note.target).cloned() else {
            continue;
        };
        let conn = state_diagram_note_connector(
            &super::super::note::NoteBounds {
                left: nb.left,
                top: nb.top,
                width: nb.width,
                height: nb.height,
                center_y: nb.center_y,
                note: nb.note.clone(),
                connector: nb.connector.clone(),
            },
            &super::super::note::TargetBounds {
                left: target.left,
                top: target.top,
                width: target.width,
                height: target.height,
                center_y: target.center_y,
            },
        );
        let claim = path_claim(
            &format!("note-connector:{}", nb.id),
            &format!("note-connector:{}", nb.id),
            SpatialRole::Boundary,
            &conn.points,
        );
        let hit = plan.path.iter().any(|p| {
            claim
                .spans
                .iter()
                .any(|sp| sp.y == p.y && p.x >= sp.from_x && p.x <= sp.to_x)
        });
        if hit {
            return true;
        }
    }
    false
}

fn find_body_safe_path(
    start: DiagramPoint,
    end: DiagramPoint,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    plan: &RenderPlan,
    search: &StateSearchSpace,
    budget: &mut StateSearchBudget,
) -> Option<Vec<DiagramPoint>> {
    let margin = (bounds.len() as i32 * 2).max(8);
    let composite_id = innermost_common_composite(diagram, &plan.route.base.transition);
    let composite = composite_id.as_ref().and_then(|id| bounds.get(id));
    let sb = match composite {
        Some(c) => StateSearchSpace {
            blocked: search.blocked.clone(),
            min_x: c.left + 1,
            min_y: c.top + 1,
            max_x: c.left + c.width - 2,
            max_y: c.top + c.height - 2,
        },
        None => StateSearchSpace {
            blocked: search.blocked.clone(),
            min_x: search.min_x - margin,
            min_y: search
                .min_y
                .min(plan.path.iter().map(|p| p.y).min().unwrap_or(0))
                - margin,
            max_x: search
                .max_x
                .max(plan.path.iter().map(|p| p.x).max().unwrap_or(0))
                + margin,
            max_y: search
                .max_y
                .max(plan.path.iter().map(|p| p.y).max().unwrap_or(0))
                + margin,
        },
    };
    let is_free = |p: DiagramPoint| {
        p.x >= sb.min_x
            && p.x <= sb.max_x
            && p.y >= sb.min_y
            && p.y <= sb.max_y
            && !sb.blocked.contains(&format!("{}:{}", p.x, p.y))
    };
    let (pmin_x, pmin_y) = (
        plan.path.iter().map(|p| p.x).min().unwrap_or(0),
        plan.path.iter().map(|p| p.y).min().unwrap_or(0),
    );
    let (pmax_x, pmax_y) = (
        plan.path.iter().map(|p| p.x).max().unwrap_or(0),
        plan.path.iter().map(|p| p.y).max().unwrap_or(0),
    );
    let mut candidates: Vec<Vec<DiagramPoint>> = vec![
        vec![
            start,
            DiagramPoint {
                x: start.x,
                y: end.y,
            },
            end,
        ],
        vec![
            start,
            DiagramPoint {
                x: end.x,
                y: start.y,
            },
            end,
        ],
    ];
    for offset in 1..=4 {
        candidates.push(vec![
            start,
            DiagramPoint {
                x: start.x,
                y: pmin_y - offset,
            },
            DiagramPoint {
                x: end.x,
                y: pmin_y - offset,
            },
            end,
        ]);
        candidates.push(vec![
            start,
            DiagramPoint {
                x: start.x,
                y: pmax_y + offset,
            },
            DiagramPoint {
                x: end.x,
                y: pmax_y + offset,
            },
            end,
        ]);
        candidates.push(vec![
            start,
            DiagramPoint {
                x: pmin_x - offset,
                y: start.y,
            },
            DiagramPoint {
                x: pmin_x - offset,
                y: end.y,
            },
            end,
        ]);
        candidates.push(vec![
            start,
            DiagramPoint {
                x: pmax_x + offset,
                y: start.y,
            },
            DiagramPoint {
                x: pmax_x + offset,
                y: end.y,
            },
            end,
        ]);
    }
    let mut direct: Vec<Vec<DiagramPoint>> = candidates
        .into_iter()
        .map(|pts| orthogonal_path_points(&pts))
        .filter(|pts| pts.iter().all(|p| is_free(*p)))
        .collect();
    direct.sort_by_key(|p| p.len());
    if let Some(first) = direct.into_iter().next() {
        return Some(first);
    }
    find_state_manhattan_path(&[start], end, &sb, &sb, budget, is_free)
}

pub(super) fn connection_direction(from: DiagramPoint, to: DiagramPoint) -> Direction {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    if dx.abs() >= dy.abs() && dx != 0 {
        if dx > 0 {
            Direction::Right
        } else {
            Direction::Left
        }
    } else if dy != 0 {
        if dy > 0 {
            Direction::Down
        } else {
            Direction::Up
        }
    } else {
        Direction::Right
    }
}

fn render_body_safe_plan(
    plan: &RenderPlan,
    safe_path: &[DiagramPoint],
    prefix: &[DiagramPoint],
    suffix: &[DiagramPoint],
    source_char: Option<&str>,
) -> RenderPlan {
    let prefix_keys: HashSet<String> = prefix.iter().map(|p| format!("{}:{}", p.x, p.y)).collect();
    let mut cells: Vec<RenderCell> = match source_char {
        Some(ch) => prefix
            .iter()
            .map(|p| RenderCell::Char {
                x: p.x,
                y: p.y,
                ch: ch.to_string(),
            })
            .collect(),
        None => plan
            .cells
            .iter()
            .filter(|c| prefix_keys.contains(&format!("{}:{}", c.x(), c.y())))
            .cloned()
            .collect(),
    };
    let mut full_path: Vec<DiagramPoint> = prefix.to_vec();
    full_path.extend(safe_path.iter().cloned());
    full_path.extend(suffix.iter().cloned());
    let previous = prefix.last().copied();
    for (i, point) in safe_path.iter().enumerate() {
        if i == safe_path.len() - 1 {
            let dir = connection_direction(
                *point,
                DiagramPoint {
                    x: plan.route.base.to.center_x,
                    y: plan.route.base.to.center_y,
                },
            );
            if plan.route.base.target_is_hidden_marker {
                let ch = if matches!(dir, Direction::Left | Direction::Right) {
                    "─"
                } else {
                    "│"
                };
                cells.push(RenderCell::Char {
                    x: point.x,
                    y: point.y,
                    ch: ch.to_string(),
                });
            } else {
                cells.push(RenderCell::Arrow {
                    x: point.x,
                    y: point.y,
                    direction: dir,
                });
            }
            continue;
        }
        let before = if i == 0 {
            previous
        } else {
            Some(safe_path[i - 1])
        };
        let after = safe_path[i + 1];
        let mut dirs: HashSet<Direction> = HashSet::new();
        if let Some(b) = before {
            dirs.insert(connection_direction(*point, b));
        }
        dirs.insert(connection_direction(*point, after));
        cells.push(RenderCell::Char {
            x: point.x,
            y: point.y,
            ch: diagram_line_glyph(&dirs, CornerStyle::Rounded, LineStyle::Single).to_string(),
        });
    }
    RenderPlan {
        route: plan.route.clone(),
        cells,
        path: full_path,
        label: plan.label.clone(),
        path_repaired: true,
    }
}

fn state_route_ports(bounds: &BoxBounds) -> Vec<(DiagramPoint, DiagramPoint, &'static str)> {
    [
        (
            DiagramPoint {
                x: bounds.center_x,
                y: bounds.top - 1,
            },
            DiagramPoint {
                x: bounds.center_x,
                y: bounds.top,
            },
            ROUNDED.bottom_t,
        ),
        (
            DiagramPoint {
                x: bounds.center_x,
                y: bounds.top + bounds.height,
            },
            DiagramPoint {
                x: bounds.center_x,
                y: bounds.top + bounds.height - 1,
            },
            ROUNDED.top_t,
        ),
        (
            DiagramPoint {
                x: bounds.left - 1,
                y: bounds.center_y,
            },
            DiagramPoint {
                x: bounds.left,
                y: bounds.center_y,
            },
            ROUNDED.right_t,
        ),
        (
            DiagramPoint {
                x: bounds.left + bounds.width,
                y: bounds.center_y,
            },
            DiagramPoint {
                x: bounds.left + bounds.width - 1,
                y: bounds.center_y,
            },
            ROUNDED.left_t,
        ),
    ]
    .into_iter()
    .filter(|(o, _, _)| o.x >= 0)
    .collect()
}

fn alternate_body_safe(
    plan: &RenderPlan,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
    search: &StateSearchSpace,
    budget: &mut StateSearchBudget,
) -> RenderPlan {
    let mut cands: Vec<RenderPlan> = Vec::new();
    for (s_out, s_border, s_char) in state_route_ports(&plan.route.base.from) {
        for (t_out, _, _) in state_route_ports(&plan.route.base.to) {
            let Some(safe) =
                find_body_safe_path(s_out, t_out, diagram, bounds, plan, search, budget)
            else {
                continue;
            };
            let prefix: Vec<DiagramPoint> =
                if plan.route.base.from.width > 1 && plan.route.base.from.height > 1 {
                    vec![s_border]
                } else {
                    vec![]
                };
            let suffix: Vec<DiagramPoint> =
                if plan.route.base.target_is_choice || plan.route.base.target_is_hidden_marker {
                    vec![DiagramPoint {
                        x: plan.route.base.to.left,
                        y: plan.route.base.to.top,
                    }]
                } else {
                    vec![]
                };
            let repaired = render_body_safe_plan(plan, &safe, &prefix, &suffix, Some(s_char));
            if !route_intersects_unrelated(&repaired, diagram, bounds, note_bounds) {
                cands.push(repaired);
            }
        }
    }
    cands.sort_by_key(|p| p.path.len());
    cands.into_iter().next().unwrap_or_else(|| plan.clone())
}

pub(super) fn body_safe_plan(
    plan: &RenderPlan,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
    search: &StateSearchSpace,
    budget: &mut StateSearchBudget,
    force_repair: bool,
) -> RenderPlan {
    if !force_repair && !route_intersects_unrelated(plan, diagram, bounds, note_bounds) {
        return plan.clone();
    }
    let source_out = plan
        .path
        .iter()
        .position(|p| !point_inside(*p, &plan.route.base.from.rect()));
    let target_out = plan
        .path
        .iter()
        .rposition(|p| !point_inside(*p, &plan.route.base.to.rect()));
    let (Some(si), Some(ti)) = (source_out, target_out) else {
        return plan.clone();
    };
    if ti < si {
        return plan.clone();
    }
    let Some(safe) = find_body_safe_path(
        plan.path[si],
        plan.path[ti],
        diagram,
        bounds,
        plan,
        search,
        budget,
    ) else {
        return alternate_body_safe(plan, diagram, bounds, note_bounds, search, budget);
    };
    let prefix = &plan.path[..si];
    let suffix = &plan.path[ti + 1..];
    let repaired = render_body_safe_plan(plan, &safe, prefix, suffix, None);
    if safe.len() <= plan.path.len() + 4 {
        return repaired;
    }
    let alternate = alternate_body_safe(plan, diagram, bounds, note_bounds, search, budget);
    if alternate.path.len() < repaired.path.len() && alternate.path_repaired {
        alternate
    } else {
        repaired
    }
}
