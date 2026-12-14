//! Transition render plans and label placement along their paths.

use super::body_safe::{body_safe_plan, create_render_plan};
use super::planning::{path_claim, rect_claim};
use super::route_plans::create_state_transition_route_plans;
use super::{RenderLabel, RenderPlan, RouteKind};
use crate::merman::core::geometry::DiagramPoint;
use crate::merman::core::spatial::{SpatialIndex, SpatialRole, spatial_rect_claim};
use crate::merman::core::text::diagram_text_width;
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;
use crate::merman::state::note::state_diagram_note_connector;
use crate::merman::state::search::{StateSearchBudget, create_state_search_space};
use crate::merman::state::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use std::collections::{HashMap, HashSet};

fn label_distance_to_path(x: i32, y: i32, w: i32, h: i32, path: &[DiagramPoint]) -> i32 {
    path.iter()
        .map(|p| {
            let dx = if p.x < x {
                x - p.x
            } else if p.x >= x + w {
                p.x - (x + w - 1)
            } else {
                0
            };
            let dy = if p.y < y {
                y - p.y
            } else if p.y >= y + h {
                p.y - (y + h - 1)
            } else {
                0
            };
            dx + dy
        })
        .min()
        .unwrap_or(0)
}

fn label_candidates(plan: &RenderPlan, w: i32, h: i32) -> Vec<(i32, i32)> {
    let mut map: HashMap<String, (i32, i32)> = HashMap::new();
    let add = |x: i32, y: i32, map: &mut HashMap<String, (i32, i32)>| {
        map.insert(format!("{x}:{y}"), (x, y));
    };
    if let Some(l) = &plan.label
        && (!plan.path_repaired || label_distance_to_path(l.x, l.y, w, h, &plan.path) <= 4)
    {
        add(l.x, l.y, &mut map);
    }
    for p in &plan.path {
        add(p.x + 2, p.y - h / 2, &mut map);
        add(p.x - w - 2, p.y - h / 2, &mut map);
        add(p.x - w / 2, p.y - h - 1, &mut map);
        add(p.x - w / 2, p.y + 2, &mut map);
    }
    let pref = plan
        .label
        .as_ref()
        .map(|l| (l.x, l.y))
        .unwrap_or_else(|| plan.path.first().map(|p| (p.x, p.y)).unwrap_or((0, 0)));
    let mut v: Vec<(i32, i32)> = map.into_values().collect();
    v.sort_by_key(|(x, y)| (x - pref.0).abs() + (y - pref.1).abs());
    v
}

fn transition_obstacles(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
) -> SpatialIndex {
    let mut claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for s in &diagram.states {
        if is_hidden_composite_marker(Some(s)) {
            continue;
        }
        if let Some(b) = bounds.get(&s.id) {
            claims.push(rect_claim(&format!("state:{}", s.id), &b.rect()));
        }
    }
    for nb in note_bounds {
        claims.push(rect_claim(&format!("note:{}", nb.id), &nb.rect()));
        if let Some(target) = bounds.get(&nb.note.target) {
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
            claims.push(path_claim(
                &format!("note-connector:{}", nb.id),
                &format!("note-connector:{}", nb.id),
                SpatialRole::Boundary,
                &conn.points,
            ));
        }
    }
    SpatialIndex::empty()
        .add(&claims)
        .unwrap_or_else(|_| SpatialIndex::empty())
}

fn transitions_disjoint(a: &RenderPlan, b: &RenderPlan) -> bool {
    !(a.route.base.transition.from == b.route.base.transition.from
        || a.route.base.transition.from == b.route.base.transition.to
        || a.route.base.transition.to == b.route.base.transition.from
        || a.route.base.transition.to == b.route.base.transition.to)
}
fn transitions_reciprocal(a: &RenderPlan, b: &RenderPlan) -> bool {
    a.route.base.transition.from == b.route.base.transition.to
        && a.route.base.transition.to == b.route.base.transition.from
}
fn paths_intersect(a: &[DiagramPoint], b: &[DiagramPoint]) -> bool {
    let occ: HashSet<DiagramPoint> = a.iter().cloned().collect();
    b.iter().any(|p| occ.contains(p))
}

pub fn create_state_transition_render_plans(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    feedback_lane_y: i32,
    feedback_top_y: Option<i32>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
    repair_routes: bool,
    budget: &mut StateSearchBudget,
) -> Result<Vec<RenderPlan>, String> {
    let route_plans =
        create_state_transition_route_plans(diagram, bounds, feedback_lane_y, feedback_top_y);
    let plans: Vec<RenderPlan> = route_plans.into_iter().map(create_render_plan).collect();
    if !repair_routes {
        return place_state_transition_labels(&plans, diagram, bounds, note_bounds);
    }
    let base_obstacles = transition_obstacles(diagram, bounds, note_bounds);
    let mut repaired: Vec<RenderPlan> = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let disjoint: Vec<RenderPlan> = repaired
            .iter()
            .filter(|p| transitions_disjoint(p, plan))
            .cloned()
            .collect();
        let route_obstacles: Vec<RenderPlan> = repaired
            .iter()
            .filter(|p| {
                disjoint
                    .iter()
                    .any(|d| d.route.base.transition == p.route.base.transition && d.path == p.path)
                    || transitions_reciprocal(p, plan)
            })
            .cloned()
            .collect();
        let obstacle_claims: Vec<crate::merman::core::spatial::SpatialClaim> = route_obstacles
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                path_claim(
                    &format!("transition:{index}:obstacle:{pi}"),
                    &format!("transition:{index}:obstacle:{pi}"),
                    SpatialRole::Route,
                    &p.path,
                )
            })
            .collect();
        let space_index = base_obstacles.add(&obstacle_claims)?;
        let route_space = create_state_search_space(&space_index, |_| 0);
        let needs = disjoint
            .iter()
            .any(|p| paths_intersect(&p.path, &plan.path));
        repaired.push(body_safe_plan(
            plan,
            diagram,
            bounds,
            note_bounds,
            &route_space,
            budget,
            needs,
        ));
    }
    place_state_transition_labels(&repaired, diagram, bounds, note_bounds)
}

fn place_state_transition_labels(
    plans: &[RenderPlan],
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
) -> Result<Vec<RenderPlan>, String> {
    let claims = label_obstacle_claims(plans, diagram, bounds, note_bounds);
    let mut space = SpatialIndex::empty().add(&claims)?;
    let mut endpoint_counts: HashMap<String, i32> = HashMap::new();
    for p in plans {
        let k = format!(
            "{}\u{0}{}",
            p.route.base.transition.from, p.route.base.transition.to
        );
        *endpoint_counts.entry(k).or_insert(0) += 1;
    }
    let mut order: Vec<usize> = (0..plans.len()).collect();
    order.sort_by_key(|i| if plans[*i].path_repaired { 1 } else { 0 });
    let mut placed: HashMap<usize, RenderPlan> = HashMap::new();
    for plan_index in order {
        let plan = &plans[plan_index];
        let Some(label) = &plan.label else {
            placed.insert(plan_index, plan.clone());
            continue;
        };
        let ekey = format!(
            "{}\u{0}{}",
            plan.route.base.transition.from, plan.route.base.transition.to
        );
        let fit = LabelFit::new(plans, plan_index, label, &endpoint_counts, &ekey);
        let (w, h) = (fit.w, fit.h);
        let candidates = label_candidates(plan, w, h);
        let chosen: Option<(i32, i32)> = candidates.iter().copied().find(|(x, y)| {
            (!fit.strict_route_clearance || label_distance_to_path(*x, *y, w, h, &plan.path) >= 2)
                && fit.is_clear(&space, *x, *y)
        });
        let (mut x, mut y) =
            chosen.unwrap_or_else(|| candidates.first().copied().unwrap_or((label.x, label.y)));
        if chosen.is_none()
            && let Some(found) = spiral_search(x, y, |cx, cy| {
                let pd = label_distance_to_path(cx, cy, w, h, &plan.path);
                (2..=8).contains(&pd) && fit.is_clear(&space, cx, cy)
            })
        {
            (x, y) = found;
        }
        if !fit.is_clear(&space, x, y)
            && let Some(found) = spiral_search(x, y, |cx, cy| fit.is_clear(&space, cx, cy))
        {
            (x, y) = found;
        }
        if !fit.is_clear(&space, x, y) {
            return Err(format!("Transition {ekey} has no clear label position"));
        }
        let claim = fit.claim(x, y)?;
        space = space.add(&[claim])?;
        let mut np = plan.clone();
        np.label = Some(RenderLabel {
            x,
            y,
            lines: label.lines.clone(),
        });
        placed.insert(plan_index, np);
    }
    Ok(plans
        .iter()
        .enumerate()
        .map(|(i, p)| placed.get(&i).cloned().unwrap_or_else(|| p.clone()))
        .collect())
}

/// The first point around `(x, y)`, by growing Manhattan distance (1..500), that `accept`s.
fn spiral_search(x: i32, y: i32, mut accept: impl FnMut(i32, i32) -> bool) -> Option<(i32, i32)> {
    for dist in 1..500 {
        for dx in -dist..=dist {
            let dx: i32 = dx;
            let dy = dist - dx.abs();
            let ys: Vec<i32> = if dy == 0 {
                vec![y]
            } else {
                vec![y - dy, y + dy]
            };
            for cand_y in ys {
                let cand_x = x + dx;
                if accept(cand_x, cand_y) {
                    return Some((cand_x, cand_y));
                }
            }
        }
    }
    None
}

/// Size and clearance rules for placing one transition label.
struct LabelFit {
    plan_index: usize,
    w: i32,
    h: i32,
    state_pad: i32,
    strict_route_clearance: bool,
    /// Vertical band `(top, bottom)` the label must stay within.
    corridor: Option<(i32, i32)>,
}

impl LabelFit {
    fn new(
        plans: &[RenderPlan],
        plan_index: usize,
        label: &RenderLabel,
        endpoint_counts: &HashMap<String, i32>,
        ekey: &str,
    ) -> LabelFit {
        let plan = &plans[plan_index];
        let w = label
            .lines
            .iter()
            .map(|l| diagram_text_width(l))
            .max()
            .unwrap_or(0);
        let h = label.lines.len() as i32;
        let needs_lane = endpoint_counts.get(ekey).copied().unwrap_or(0) > 1;
        let state_pad = if needs_lane || h > 1 { 1 } else { 0 };
        let shares_loop = plans.iter().any(|c| {
            c.route.base.transition.from == plan.route.base.transition.from
                && ((c.route.kind == RouteKind::Vertical
                    && matches!(plan.route.kind, RouteKind::SelfLane { .. }))
                    || (matches!(c.route.kind, RouteKind::SelfLane { .. })
                        && plan.route.kind == RouteKind::Vertical))
        });
        let corridor_top: Option<i32> = if matches!(plan.route.kind, RouteKind::SideParallel { .. })
            && plans.iter().any(|c| {
                c.route.base.transition.to == plan.route.base.transition.to
                    && c.route.base.transition != plan.route.base.transition
            }) {
            Some(plan.path.iter().map(|p| p.y).min().unwrap_or(0))
        } else if shares_loop
            && (matches!(plan.route.kind, RouteKind::SelfLane { .. })
                || (plan.route.kind == RouteKind::Vertical
                    && plan.route.base.from.center_y < plan.route.base.to.center_y))
        {
            Some(plan.route.base.from.top + plan.route.base.from.height)
        } else {
            None
        };
        let corridor =
            corridor_top.map(|ct| (ct, plan.path.iter().map(|p| p.y).max().unwrap_or(0)));
        let strict_route_clearance = plan.path_repaired
            || matches!(plan.route.kind, RouteKind::SideParallel { .. })
            || needs_lane
            || corridor_top.is_some();
        LabelFit {
            plan_index,
            w,
            h,
            state_pad,
            strict_route_clearance,
            corridor,
        }
    }

    fn claim(&self, x: i32, y: i32) -> Result<crate::merman::core::spatial::SpatialClaim, String> {
        let id = format!("label:{}", self.plan_index);
        spatial_rect_claim(
            &id,
            &id,
            SpatialRole::Label,
            &crate::merman::core::geometry::DiagramBounds {
                left: x,
                top: y,
                width: self.w,
                height: self.h,
                center_x: 0,
                center_y: 0,
            },
        )
    }

    fn is_clear(&self, space: &SpatialIndex, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        if let Some((ct, cb)) = self.corridor
            && (y < ct || y > cb)
        {
            return false;
        }
        let Ok(claim) = self.claim(x, y) else {
            return false;
        };
        let mut by_role: HashMap<SpatialRole, crate::merman::core::spatial::SpatialClearance> =
            HashMap::new();
        if self.state_pad > 0 {
            by_role.insert(
                SpatialRole::Body,
                crate::merman::core::spatial::SpatialClearance {
                    x: self.state_pad,
                    y: self.state_pad,
                },
            );
        }
        by_role.insert(
            SpatialRole::Label,
            crate::merman::core::spatial::SpatialClearance { x: 1, y: 1 },
        );
        if self.strict_route_clearance {
            by_role.insert(
                SpatialRole::Route,
                crate::merman::core::spatial::SpatialClearance { x: 1, y: 0 },
            );
        }
        let policy = crate::merman::core::spatial::SpatialCollisionPolicy {
            clearance: crate::merman::core::spatial::SpatialClearancePolicy::ByRole(by_role),
            ..Default::default()
        };
        space.is_free(&claim, &policy).unwrap_or(false)
    }
}

/// Claims labels must avoid: visible states, routes, composite borders, notes and note connectors.
fn label_obstacle_claims(
    plans: &[RenderPlan],
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::super::layout::StateDiagramNoteBounds],
) -> Vec<crate::merman::core::spatial::SpatialClaim> {
    let mut claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for s in &diagram.states {
        if is_hidden_composite_marker(Some(s)) {
            continue;
        }
        if let Some(b) = bounds.get(&s.id) {
            claims.push(rect_claim(&format!("state:{}", s.id), &b.rect()));
        }
    }
    for (i, plan) in plans.iter().enumerate() {
        claims.push(path_claim(
            &format!("route:{i}"),
            &format!("route:{i}"),
            SpatialRole::Route,
            &plan.path,
        ));
    }
    for comp in &diagram.composites {
        if let Some(b) = bounds.get(&comp.id) {
            claims.push(path_claim(
                &format!("composite:{}", comp.id),
                &format!("composite:{}", comp.id),
                SpatialRole::Boundary,
                &[
                    DiagramPoint {
                        x: b.left,
                        y: b.top,
                    },
                    DiagramPoint {
                        x: b.left + b.width - 1,
                        y: b.top,
                    },
                    DiagramPoint {
                        x: b.left + b.width - 1,
                        y: b.top + b.height - 1,
                    },
                    DiagramPoint {
                        x: b.left,
                        y: b.top + b.height - 1,
                    },
                    DiagramPoint {
                        x: b.left,
                        y: b.top,
                    },
                ],
            ));
        }
    }
    for nb in note_bounds {
        claims.push(rect_claim(&format!("note:{}", nb.id), &nb.rect()));
        if let Some(target) = bounds.get(&nb.note.target) {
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
            claims.push(path_claim(
                &format!("note-connector:{}", nb.id),
                &format!("note-connector:{}", nb.id),
                SpatialRole::Boundary,
                &conn.points,
            ));
        }
    }
    claims
}
