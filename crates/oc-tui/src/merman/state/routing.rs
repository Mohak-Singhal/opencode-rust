//! Port of upstream `state/routing.ts` (route plans + render plans).
use super::layout::StateDiagramBoxBounds as BoxBounds;
use super::note::state_diagram_note_connector;
use super::search::{
    StateSearchBudget, StateSearchSpace, create_state_search_budget, create_state_search_space,
    find_state_manhattan_path,
};
use super::types::*;
use super::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use crate::merman::core::drawing::{BORDER_ROUNDED, CornerStyle, LineStyle, diagram_line_glyph};
use crate::merman::core::geometry::{DiagramPoint, Direction, orthogonal_path_points};
use crate::merman::core::spatial::{
    SpatialIndex, SpatialRole, spatial_path_claim, spatial_rect_claim,
};
use crate::merman::core::text::{diagram_text_width, split_diagram_lines};
use std::collections::{HashMap, HashSet};

pub type PathPoint = DiagramPoint;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteBase {
    pub transition: StateTransition,
    pub from: BoxBounds,
    pub to: BoxBounds,
    pub target_is_choice: bool,
    pub target_is_hidden_marker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteKind {
    SelfLane {
        lane: i32,
    },
    HorizontalForward {
        left_to_right: bool,
    },
    BottomFeedback {
        rail_y: i32,
        approach_x: i32,
    },
    TopFeedback {
        rail_y: i32,
    },
    BottomParallel {
        rail_y: i32,
        approach_x: i32,
    },
    VerticalElbow {
        has_reverse: bool,
        offset_connector: bool,
    },
    SideParallel {
        rail_x: i32,
        target_approach: Option<NotePositionSideApproach>,
    },
    Vertical,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePositionSideApproach {
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutePlan {
    pub base: RouteBase,
    pub kind: RouteKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderCell {
    Char {
        x: i32,
        y: i32,
        ch: String,
    },
    Arrow {
        x: i32,
        y: i32,
        direction: Direction,
    },
}
impl RenderCell {
    pub fn x(&self) -> i32 {
        match self {
            Self::Char { x, .. } => *x,
            Self::Arrow { x, .. } => *x,
        }
    }
    pub fn y(&self) -> i32 {
        match self {
            Self::Char { y, .. } => *y,
            Self::Arrow { y, .. } => *y,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderLabel {
    pub x: i32,
    pub y: i32,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderPlan {
    pub route: RoutePlan,
    pub cells: Vec<RenderCell>,
    pub path: Vec<PathPoint>,
    pub label: Option<RenderLabel>,
    pub path_repaired: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StateTransitionRenderOptions {
    pub feedback_top_y: Option<i32>,
    pub note_bounds: Vec<super::layout::StateDiagramNoteBounds>,
    pub repair_routes: bool,
    pub search_budget: Option<StateSearchBudget>,
}

#[derive(Clone, Debug)]
pub struct JunctionPlan {
    pub state: StateDiagramState,
    pub bounds: BoxBounds,
    pub connections: HashSet<Direction>,
    pub transitions: Vec<StateTransition>,
    pub is_choice: bool,
}

pub fn measure_state_transition_label(label: &str) -> (Vec<String>, i32, i32) {
    if label.is_empty() {
        return (vec![], 0, 0);
    }
    let lines = split_diagram_lines(label);
    let w = lines
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0);
    let h = lines.len() as i32;
    (lines, w, h)
}
pub fn has_reverse_transition(diagram: &StateDiagram, t: &StateTransition) -> bool {
    diagram
        .transitions
        .iter()
        .any(|o| o.from == t.to && o.to == t.from)
}
fn has_reverse_visible(diagram: &StateVisibleDiagram, t: &StateTransition) -> bool {
    diagram
        .transitions
        .iter()
        .any(|o| o.from == t.to && o.to == t.from)
}
pub fn is_state_horizontal_feedback(
    direction: StateDirection,
    from: &BoxBounds,
    to: &BoxBounds,
) -> bool {
    if direction == StateDirection::Rl {
        to.center_x > from.center_x
    } else {
        to.center_x < from.center_x
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FeedbackSide {
    Bottom,
    Top,
}
#[derive(Clone, Debug)]
struct FeedbackAlloc {
    side: FeedbackSide,
    rail_y: i32,
}
#[derive(Clone, Debug)]
struct FeedbackInterval {
    transition: StateTransition,
    left: i32,
    right: i32,
    side: Option<FeedbackSide>,
}

fn intervals_overlap(l: i32, r: i32, l2: i32, r2: i32) -> bool {
    l <= r2 && l2 <= r
}
fn intervals_cross(a: &FeedbackInterval, b: &FeedbackInterval) -> bool {
    (a.left < b.left && b.left < a.right && a.right < b.right)
        || (b.left < a.left && a.left < b.right && b.right < a.right)
}

fn create_feedback_allocations(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    feedback_lane_y: i32,
    lane_gap: i32,
    feedback_top_y: Option<i32>,
) -> HashMap<usize, FeedbackAlloc> {
    // Keyed by transition index (upstream keys by object identity).
    let mut out: HashMap<usize, FeedbackAlloc> = HashMap::new();
    if !matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl) {
        return out;
    }
    let top_lane_y =
        feedback_top_y.unwrap_or_else(|| bounds.values().map(|b| b.top).min().unwrap_or(0) - 3);
    let mut intervals: Vec<FeedbackInterval> = Vec::new();
    for (ti, t) in diagram.transitions.iter().enumerate() {
        let (Some(from), Some(to)) = (bounds.get(&t.from), bounds.get(&t.to)) else {
            continue;
        };
        if t.from == t.to || !is_state_horizontal_feedback(diagram.direction, from, to) {
            continue;
        }
        if from.center_y != to.center_y && !(from.center_y > to.center_y) {
            continue;
        }
        intervals.push(FeedbackInterval {
            transition: t.clone(),
            left: from.center_x.min(to.center_x),
            right: from.center_x.max(to.center_x),
            side: None,
        });
        let _ = ti;
    }
    let mut sided: HashMap<FeedbackSide, Vec<FeedbackInterval>> =
        [(FeedbackSide::Bottom, vec![]), (FeedbackSide::Top, vec![])]
            .into_iter()
            .collect();
    let mut canonical: HashMap<String, FeedbackSide> = HashMap::new();
    for interval in intervals.iter_mut() {
        let key = format!(
            "{}\u{0}{}",
            interval.transition.from, interval.transition.to
        );
        let side = match canonical.get(&key) {
            Some(s) => Some(*s),
            None => [FeedbackSide::Bottom, FeedbackSide::Top]
                .into_iter()
                .find(|cand| !sided[cand].iter().any(|e| intervals_cross(e, interval))),
        };
        let Some(side) = side else { continue };
        canonical.insert(key, side);
        interval.side = Some(side);
        sided.get_mut(&side).unwrap().push(interval.clone());
    }
    for (side, list) in [
        (
            FeedbackSide::Bottom,
            sided.remove(&FeedbackSide::Bottom).unwrap(),
        ),
        (FeedbackSide::Top, sided.remove(&FeedbackSide::Top).unwrap()),
    ] {
        let mut by_width = list;
        by_width.sort_by_key(|i| i.right - i.left);
        let mut occupied: Vec<(i32, i32, i32)> = Vec::new(); // lane, left, right
        for interval in &by_width {
            let mut lane = 0;
            while occupied.iter().any(|(l, ol, orr)| {
                *l == lane && intervals_overlap(*ol, *orr, interval.left, interval.right)
            }) {
                lane += 1;
            }
            let rail_y = if side == FeedbackSide::Bottom {
                feedback_lane_y + lane * lane_gap
            } else {
                top_lane_y - lane * lane_gap
            };
            occupied.push((lane, interval.left, interval.right));
            // find transition index
            if let Some(ti) = diagram.transitions.iter().position(|t| {
                t.from == interval.transition.from
                    && t.to == interval.transition.to
                    && t.label == interval.transition.label
            }) {
                out.insert(ti, FeedbackAlloc { side, rail_y });
            }
        }
    }
    out
}

fn has_opposing_top_connector(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
) -> bool {
    let (Some(from), Some(to)) = (bounds.get(&t.from), bounds.get(&t.to)) else {
        return false;
    };
    if from.center_y == to.center_y {
        return false;
    }
    let lower_id = if from.center_y > to.center_y {
        t.from.clone()
    } else {
        t.to.clone()
    };
    let lower = bounds[&lower_id].clone();
    let leaves_lower = t.from == lower_id;
    diagram.transitions.iter().any(|o| {
        if o == t
            || (if leaves_lower {
                o.to != lower_id
            } else {
                o.from != lower_id
            })
        {
            return false;
        }
        let (Some(of), Some(ot)) = (bounds.get(&o.from), bounds.get(&o.to)) else {
            return false;
        };
        if of.center_y.max(ot.center_y) != lower.center_y {
            return false;
        }
        if o.from != lower_id {
            return true;
        }
        !(matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl)
            && is_state_horizontal_feedback(diagram.direction, of, ot))
    })
}

fn vertical_corridor_crosses(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
) -> bool {
    let top = (from.top + from.height).min(to.top + to.height);
    let bottom = (from.top - 1).max(to.top - 1);
    diagram.states.iter().any(|s| {
        if s.id == t.from || s.id == t.to || is_hidden_composite_marker(Some(s)) {
            return false;
        }
        let Some(b) = bounds.get(&s.id) else {
            return false;
        };
        from.center_x >= b.left
            && from.center_x < b.left + b.width
            && top < b.top + b.height
            && bottom >= b.top
    })
}
fn has_vertical_corridor(from: &BoxBounds, to: &BoxBounds) -> bool {
    if from.center_y < to.center_y {
        from.top + from.height <= to.top - 1
    } else {
        from.top - 1 >= to.top + to.height
    }
}

fn rect_claim(
    id: &str,
    b: &crate::merman::core::geometry::DiagramBounds,
) -> crate::merman::core::spatial::SpatialClaim {
    spatial_rect_claim(id, id, SpatialRole::Body, b).unwrap_or(
        crate::merman::core::spatial::SpatialClaim {
            id: id.into(),
            owner: id.into(),
            role: SpatialRole::Body,
            spans: vec![],
        },
    )
}
fn path_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    pts: &[DiagramPoint],
) -> crate::merman::core::spatial::SpatialClaim {
    spatial_path_claim(id, owner, role, pts).unwrap_or(crate::merman::core::spatial::SpatialClaim {
        id: id.into(),
        owner: owner.into(),
        role,
        spans: vec![],
    })
}
fn state_space(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
) -> SpatialIndex {
    let mut claims = Vec::new();
    for s in &diagram.states {
        if s.id == t.from || s.id == t.to || is_hidden_composite_marker(Some(s)) {
            continue;
        }
        if let Some(b) = bounds.get(&s.id) {
            claims.push(rect_claim(&format!("state:{}", s.id), &b.rect()));
        }
    }
    SpatialIndex::empty()
        .add(&claims)
        .unwrap_or_else(|_| SpatialIndex::empty())
}

fn horizontal_corridor_crosses(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
) -> bool {
    let ltr = from.center_x <= to.center_x;
    let start_x = if ltr {
        from.left + from.width
    } else {
        from.left - 1
    };
    let end_x = if ltr { to.left - 1 } else { to.left + to.width };
    let space = state_space(diagram, t, bounds);
    let corridor = path_claim(
        &format!("corridor:{}:{}", t.from, t.to),
        &format!("transition:{}:{}", t.from, t.to),
        SpatialRole::Route,
        &[
            DiagramPoint {
                x: start_x,
                y: from.center_y,
            },
            DiagramPoint {
                x: end_x,
                y: from.center_y,
            },
        ],
    );
    !space
        .is_free(&corridor, &Default::default())
        .unwrap_or(false)
}

fn bottom_approach_x(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    rail_y: i32,
) -> i32 {
    let target_x = if to.width > 1 {
        if from.center_x > to.center_x {
            to.left + 1
        } else {
            to.left + to.width - 2
        }
    } else {
        to.center_x
    };
    let target_bottom_y = to.top + to.height;
    let (top, bottom) = (target_bottom_y.min(rail_y), target_bottom_y.max(rail_y));
    let is_clear = |x: i32| -> bool {
        !diagram.states.iter().any(|s| {
            if s.id == t.from || s.id == t.to || is_hidden_composite_marker(Some(s)) {
                return false;
            }
            let Some(b) = bounds.get(&s.id) else {
                return false;
            };
            x >= b.left && x < b.left + b.width && top < b.top + b.height && bottom >= b.top
        })
    };
    if is_clear(target_x) {
        return target_x;
    }
    let max_x = target_x.max(bounds.values().map(|b| b.left + b.width).max().unwrap_or(0)) + 1;
    for dist in 1..=max_x {
        if is_clear(target_x + dist) {
            return target_x + dist;
        }
        let left = target_x - dist;
        if left >= 0 && is_clear(left) {
            return left;
        }
    }
    target_x
}

fn inner_connector_x(b: &BoxBounds, preferred: i32) -> i32 {
    if b.width <= 2 {
        return b.center_x;
    }
    (b.left + 1).max((b.left + b.width - 2).min(preferred))
}

fn side_parallel_target_approach(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    rail_x: i32,
) -> Option<NotePositionSideApproach> {
    let space = state_space(diagram, t, bounds);
    let target_side_x = to.left + to.width;
    let claim = |pts: &[DiagramPoint]| {
        path_claim(
            &format!("side-target:{}:{}", t.from, t.to),
            "side-target",
            SpatialRole::Route,
            pts,
        )
    };
    if space
        .is_free(
            &claim(&[
                DiagramPoint {
                    x: rail_x,
                    y: to.center_y,
                },
                DiagramPoint {
                    x: target_side_x,
                    y: to.center_y,
                },
            ]),
            &Default::default(),
        )
        .unwrap_or(false)
    {
        return None;
    }
    let target_x = inner_connector_x(to, from.center_x);
    let preferred = if from.center_y > to.center_y {
        NotePositionSideApproach::Top
    } else {
        NotePositionSideApproach::Bottom
    };
    let order = [
        preferred,
        if preferred == NotePositionSideApproach::Top {
            NotePositionSideApproach::Bottom
        } else {
            NotePositionSideApproach::Top
        },
    ];
    order.into_iter().find(|side| {
        let rail_y = if *side == NotePositionSideApproach::Top {
            to.top - 2
        } else {
            to.top + to.height + 1
        };
        let target_y = if *side == NotePositionSideApproach::Top {
            to.top - 1
        } else {
            to.top + to.height
        };
        space
            .is_free(
                &claim(&[
                    DiagramPoint {
                        x: rail_x,
                        y: rail_y,
                    },
                    DiagramPoint {
                        x: target_x,
                        y: rail_y,
                    },
                    DiagramPoint {
                        x: target_x,
                        y: target_y,
                    },
                ]),
                &Default::default(),
            )
            .unwrap_or(false)
    })
}

fn containing_composites(diagram: &StateVisibleDiagram, id: &str) -> Vec<String> {
    let states_by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let comps_by_id: HashMap<String, StateComposite> = diagram
        .composites
        .iter()
        .map(|c| (c.id.clone(), c.clone()))
        .collect();
    let mut ids = Vec::new();
    let mut parent = states_by_id
        .get(id)
        .and_then(|s| s.parent_id.clone())
        .or_else(|| comps_by_id.get(id).and_then(|c| c.parent_id.clone()));
    while let Some(p) = parent {
        ids.push(p.clone());
        parent = comps_by_id.get(&p).and_then(|c| c.parent_id.clone());
    }
    ids
}
fn innermost_common_composite(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
) -> Option<String> {
    let target: HashSet<String> = containing_composites(diagram, &t.to).into_iter().collect();
    containing_composites(diagram, &t.from)
        .into_iter()
        .find(|id| target.contains(id))
}

pub fn create_state_transition_route_plans(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    feedback_lane_y: i32,
    feedback_top_y: Option<i32>,
) -> Vec<RoutePlan> {
    let states_by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let mut endpoint_occ: HashMap<String, i32> = HashMap::new();
    let mut self_occ: HashMap<String, i32> = HashMap::new();
    let ell_gap = diagram
        .transitions
        .iter()
        .map(|t| measure_state_transition_label(&t.label).2 + 2)
        .max()
        .unwrap_or(0)
        .max(3);
    let mut next_side_rail = bounds
        .values()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0)
        + 3;
    let mut side_rail_lanes: HashMap<String, i32> = HashMap::new();
    let allocations =
        create_feedback_allocations(diagram, bounds, feedback_lane_y, ell_gap, feedback_top_y);
    let mut next_bottom_rail = (feedback_lane_y - ell_gap).max(
        allocations
            .values()
            .filter(|a| a.side == FeedbackSide::Bottom)
            .map(|a| a.rail_y)
            .max()
            .unwrap_or(i32::MIN / 2),
    ) + ell_gap;

    let mut allocate_side_rail = |t: &StateTransition,
                                  side_rail_lanes: &mut HashMap<String, i32>,
                                  next_side_rail: &mut i32|
     -> i32 {
        if let Some(cid) = innermost_common_composite(diagram, t) {
            if let Some(comp) = bounds.get(&cid) {
                let lane = *side_rail_lanes.get(&cid).unwrap_or(&0);
                side_rail_lanes.insert(cid.clone(), lane + 1);
                let descendant_right = diagram
                    .states
                    .iter()
                    .filter(|s| containing_composites(diagram, &s.id).contains(&cid))
                    .filter_map(|s| bounds.get(&s.id).map(|b| b.left + b.width))
                    .max()
                    .unwrap_or(comp.left + 1)
                    .max(comp.left + 1);
                return (descendant_right + 2 + lane * 3).min(comp.left + comp.width - 2);
            }
        }
        let rail = *next_side_rail;
        *next_side_rail += 3;
        rail
    };

    let mut plans: Vec<RoutePlan> = Vec::new();
    for (ti, t) in diagram.transitions.iter().enumerate() {
        let (Some(from), Some(to)) = (bounds.get(&t.from), bounds.get(&t.to)) else {
            continue;
        };
        let (from, to) = (from.clone(), to.clone());
        let target_state = states_by_id.get(&t.to);
        let base = RouteBase {
            transition: t.clone(),
            from: from.clone(),
            to: to.clone(),
            target_is_choice: target_state.is_some_and(|s| s.kind == StateKind::Choice),
            target_is_hidden_marker: is_hidden_composite_marker(target_state),
        };
        let alloc_side =
            |next_side_rail: &mut i32, side_rail_lanes: &mut HashMap<String, i32>| -> RoutePlan {
                let rail_x = allocate_side_rail(t, side_rail_lanes, next_side_rail);
                RoutePlan {
                    base: base.clone(),
                    kind: RouteKind::SideParallel {
                        rail_x,
                        target_approach: side_parallel_target_approach(
                            diagram, t, &from, &to, bounds, rail_x,
                        ),
                    },
                }
            };
        if t.from == t.to {
            let lane = *self_occ.get(&t.from).unwrap_or(&0);
            self_occ.insert(t.from.clone(), lane + 1);
            plans.push(RoutePlan {
                base,
                kind: RouteKind::SelfLane { lane },
            });
            continue;
        }
        let ekey = format!("{}\u{0}{}", t.from, t.to);
        let parallel_index = *endpoint_occ.get(&ekey).unwrap_or(&0);
        endpoint_occ.insert(ekey, parallel_index + 1);
        let feedback = matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl)
            && is_state_horizontal_feedback(diagram.direction, &from, &to);
        if let Some(alloc) = allocations.get(&ti) {
            if alloc.side == FeedbackSide::Bottom {
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::BottomFeedback {
                        rail_y: alloc.rail_y,
                        approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, alloc.rail_y),
                    },
                });
            } else {
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::TopFeedback {
                        rail_y: alloc.rail_y,
                    },
                });
            }
            continue;
        }
        if parallel_index > 0 {
            if from.center_y == to.center_y {
                let rail_y = next_bottom_rail;
                next_bottom_rail += ell_gap;
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::BottomParallel {
                        rail_y,
                        approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, rail_y),
                    },
                });
            } else {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
            }
            continue;
        }
        if !matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl) {
            let from_parent = states_by_id.get(&t.from).and_then(|s| s.parent_id.clone());
            let to_parent = states_by_id.get(&t.to).and_then(|s| s.parent_id.clone());
            if from_parent.is_some() && to_parent.is_some() && from_parent != to_parent {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
                continue;
            }
            if vertical_corridor_crosses(diagram, t, &from, &to, bounds) {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
                continue;
            }
            let vertical_feedback = if diagram.direction == StateDirection::Bt {
                from.center_y < to.center_y
            } else {
                from.center_y > to.center_y
            };
            if vertical_feedback {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
                continue;
            }
            if from.center_y == to.center_y {
                if has_reverse_visible(diagram, t) && from.center_x > to.center_x {
                    let rail_y = next_bottom_rail;
                    next_bottom_rail += ell_gap;
                    plans.push(RoutePlan {
                        base,
                        kind: RouteKind::BottomParallel {
                            rail_y,
                            approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, rail_y),
                        },
                    });
                } else {
                    plans.push(RoutePlan {
                        base,
                        kind: RouteKind::HorizontalForward {
                            left_to_right: from.center_x <= to.center_x,
                        },
                    });
                }
                continue;
            }
            if !has_vertical_corridor(&from, &to) {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
                continue;
            }
            if from.center_x != to.center_x {
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::VerticalElbow {
                        has_reverse: false,
                        offset_connector: false,
                    },
                });
            } else {
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::Vertical,
                });
            }
            continue;
        }
        if from.center_y != to.center_y {
            if !has_vertical_corridor(&from, &to) {
                plans.push(alloc_side(&mut next_side_rail, &mut side_rail_lanes));
                continue;
            }
            if from.center_y > to.center_y && feedback {
                plans.push(RoutePlan {
                    base,
                    kind: RouteKind::BottomFeedback {
                        rail_y: feedback_lane_y,
                        approach_x: bottom_approach_x(
                            diagram,
                            t,
                            &from,
                            &to,
                            bounds,
                            feedback_lane_y,
                        ),
                    },
                });
                continue;
            }
            let has_rev = has_reverse_visible(diagram, t);
            let offset = has_rev || has_opposing_top_connector(diagram, t, bounds);
            plans.push(RoutePlan {
                base,
                kind: RouteKind::VerticalElbow {
                    has_reverse: has_rev,
                    offset_connector: offset,
                },
            });
            continue;
        }
        if feedback {
            plans.push(RoutePlan {
                base,
                kind: RouteKind::BottomFeedback {
                    rail_y: feedback_lane_y,
                    approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, feedback_lane_y),
                },
            });
            continue;
        }
        if horizontal_corridor_crosses(diagram, t, &from, &to, bounds) {
            let rail_y = next_bottom_rail;
            next_bottom_rail += ell_gap;
            plans.push(RoutePlan {
                base,
                kind: RouteKind::BottomParallel {
                    rail_y,
                    approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, rail_y),
                },
            });
            continue;
        }
        plans.push(RoutePlan {
            base,
            kind: RouteKind::HorizontalForward {
                left_to_right: from.center_x <= to.center_x,
            },
        });
    }
    plans
}

// ---------- Render-plan builders (upstream add* functions) ----------

struct Builder {
    route: RoutePlan,
    cells: Vec<RenderCell>,
    path: Vec<PathPoint>,
    label: Option<RenderLabel>,
}
impl Builder {
    fn add_cell(&mut self, ch: &str, x: i32, y: i32) {
        self.cells.push(RenderCell::Char {
            x,
            y,
            ch: ch.to_string(),
        });
        self.path.push(DiagramPoint { x, y });
    }
    fn add_arrow(&mut self, dir: Direction, x: i32, y: i32) {
        self.cells.push(RenderCell::Arrow {
            x,
            y,
            direction: dir,
        });
        self.path.push(DiagramPoint { x, y });
    }
    fn add_point(&mut self, x: i32, y: i32) {
        self.path.push(DiagramPoint { x, y });
    }
    fn add_label(&mut self, x: i32, y: i32, label: &str) {
        let (lines, _, _) = measure_state_transition_label(label);
        if !lines.is_empty() {
            self.label = Some(RenderLabel { x, y, lines });
        }
    }
    fn hline(&mut self, from_x: i32, to_x: i32, y: i32, dir: i32) {
        let mut x = from_x;
        loop {
            self.add_cell("─", x, y);
            if dir == 1 {
                if x >= to_x {
                    break;
                }
            } else if x <= to_x {
                break;
            }
            x += dir;
        }
    }
    fn vline(&mut self, x: i32, from_y: i32, to_y: i32, dir: i32) {
        let mut y = from_y;
        loop {
            self.add_cell("│", x, y);
            if dir == 1 {
                if y >= to_y {
                    break;
                }
            } else if y <= to_y {
                break;
            }
            y += dir;
        }
    }
}

const ROUNDED: crate::merman::core::drawing::BorderCharacters = BORDER_ROUNDED;

fn right_departure(b: &mut Builder, bounds: &BoxBounds) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(
        ROUNDED.left_t,
        bounds.left + bounds.width - 1,
        bounds.center_y,
    );
}
fn left_departure(b: &mut Builder, bounds: &BoxBounds) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.right_t, bounds.left, bounds.center_y);
}
fn bottom_departure(b: &mut Builder, bounds: &BoxBounds, x: i32) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.top_t, x, bounds.top + bounds.height - 1);
}
fn top_departure(b: &mut Builder, bounds: &BoxBounds, x: i32) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.bottom_t, x, bounds.top);
}

fn add_horizontal_forward(b: &mut Builder, left_to_right: bool) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let y = from.center_y;
    if left_to_right {
        right_departure(b, &from);
    } else {
        left_departure(b, &from);
    }
    let step = if left_to_right { 1 } else { -1 };
    let start_x = if left_to_right {
        from.left + from.width
    } else {
        from.left - 1
    };
    let end_x = if left_to_right {
        to.left - 1
    } else {
        to.left + to.width
    };
    b.hline(start_x, end_x - step, y, step);
    if b.route.base.target_is_hidden_marker {
        b.add_cell("─", end_x, y);
    } else {
        b.add_arrow(
            if left_to_right {
                Direction::Right
            } else {
                Direction::Left
            },
            end_x,
            y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, y);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let label_x = start_x.min(end_x) + (((end_x - start_x).abs() - mw) / 2).max(1);
    b.add_label(label_x, (y - mh).max(0), &t.label);
}

fn add_self_transition(b: &mut Builder, lane: i32) {
    let bounds = b.route.base.from.clone();
    let t = b.route.base.transition.clone();
    if bounds.width <= 1 || bounds.height <= 1 {
        let rail_x = bounds.left + 4 + lane * 4;
        let rail_y = bounds.top + 2 + lane * 2;
        b.hline(bounds.left + 1, rail_x - 1, bounds.top, 1);
        b.add_cell("╮", rail_x, bounds.top);
        b.vline(rail_x, bounds.top + 1, rail_y - 1, 1);
        b.add_cell("╯", rail_x, rail_y);
        b.hline(rail_x - 1, bounds.left + 1, rail_y, -1);
        b.add_cell("╰", bounds.left, rail_y);
        let mut y = rail_y - 1;
        while y > bounds.top + 1 {
            b.add_cell("│", bounds.left, y);
            y -= 1;
        }
        b.add_arrow(Direction::Up, bounds.left, bounds.top + 1);
        b.add_point(bounds.left, bounds.top);
        if !t.label.is_empty() {
            b.add_label(
                rail_x + 2,
                if lane == 0 {
                    bounds.top + 1
                } else {
                    rail_y - 1
                },
                &t.label,
            );
        }
        return;
    }
    let source_x = bounds.left + (bounds.width / 3).max(2);
    let bottom_y = bounds.top + bounds.height - 1;
    let rail_y = bottom_y + 2 + lane * 3;
    // JS: Math.max(sourceX+3, left + Math.min(width-3, Math.ceil(width*2/3))) + lane*4
    let target_x = ((source_x + 3)
        .max(bounds.left + (((bounds.width * 2) + 2) / 3).min(bounds.width - 3)))
        + lane * 4;
    bottom_departure(b, &bounds, source_x);
    b.vline(source_x, bottom_y + 1, rail_y - 1, 1);
    b.add_cell("╰", source_x, rail_y);
    for x in source_x + 1..target_x {
        b.add_cell("─", x, rail_y);
    }
    b.add_cell("╯", target_x, rail_y);
    let mut y = rail_y - 1;
    while y > bottom_y + 1 {
        b.add_cell("│", target_x, y);
        y -= 1;
    }
    b.add_arrow(Direction::Up, target_x, bottom_y + 1);
    if !t.label.is_empty() {
        b.add_label(
            target_x + 2,
            if lane == 0 { bottom_y + 1 } else { rail_y - 1 },
            &t.label,
        );
    }
}

fn outside_bottom_y(b: &BoxBounds) -> i32 {
    b.top + b.height
}
fn outside_top_y(b: &BoxBounds) -> i32 {
    b.top - 1
}

fn add_bottom_lane(b: &mut Builder, rail_y: i32, approach_x: i32) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let source_x = from.center_x;
    let target_x = if to.width > 1 {
        if source_x > to.center_x {
            to.left + 1
        } else {
            to.left + to.width - 2
        }
    } else {
        to.center_x
    };
    let cuts = target_x >= from.left && target_x <= from.left + from.width - 1;
    let rail_target_x = if cuts {
        (from.left + from.width).max(to.left + to.width) + 2
    } else {
        approach_x
    };
    let source_bottom = outside_bottom_y(&from);
    let target_bottom = outside_bottom_y(&to);
    bottom_departure(b, &from, source_x);
    b.vline(source_x, source_bottom, rail_y - 1, 1);
    b.add_cell(
        if source_x > rail_target_x {
            "╯"
        } else {
            "╰"
        },
        source_x,
        rail_y,
    );
    if source_x != rail_target_x {
        let step = if source_x < rail_target_x { 1 } else { -1 };
        let mut x = source_x + step;
        while x != rail_target_x {
            b.add_cell("─", x, rail_y);
            x += step;
        }
    }
    b.add_cell(
        if source_x > rail_target_x {
            "╰"
        } else {
            "╯"
        },
        rail_target_x,
        rail_y,
    );
    let mut y = rail_y - 1;
    while y > target_bottom {
        b.add_cell("│", rail_target_x, y);
        y -= 1;
    }
    if rail_target_x != target_x {
        b.add_cell(
            if rail_target_x < target_x {
                "╭"
            } else {
                "╮"
            },
            rail_target_x,
            target_bottom,
        );
        let step = if rail_target_x < target_x { 1 } else { -1 };
        let mut x = rail_target_x + step;
        while x != target_x {
            b.add_cell("─", x, target_bottom);
            x += step;
        }
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", target_x, target_bottom);
    } else {
        b.add_arrow(Direction::Up, target_x, target_bottom);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let room = (source_x - rail_target_x).abs() - 2;
    let label_x = if mw <= room {
        source_x.min(rail_target_x) + (((source_x - rail_target_x).abs() - mw) / 2).max(1)
    } else {
        rail_target_x + 2
    };
    b.add_label(label_x, (rail_y - mh).max(0), &t.label);
}

fn add_top_feedback(b: &mut Builder, rail_y: i32) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let source_x = from.center_x;
    let target_x = if to.width > 1 {
        if source_x > to.center_x {
            to.left + to.width - 2
        } else {
            to.left + 1
        }
    } else {
        to.center_x
    };
    let source_top = outside_top_y(&from);
    let target_top = outside_top_y(&to);
    top_departure(b, &from, source_x);
    b.vline(source_x, source_top, rail_y + 1, -1);
    b.add_cell(
        if source_x > target_x { "╮" } else { "╭" },
        source_x,
        rail_y,
    );
    if source_x != target_x {
        let step = if source_x < target_x { 1 } else { -1 };
        let mut x = source_x + step;
        while x != target_x {
            b.add_cell("─", x, rail_y);
            x += step;
        }
    }
    b.add_cell(
        if source_x > target_x { "╭" } else { "╮" },
        target_x,
        rail_y,
    );
    let mut y = rail_y + 1;
    while y < target_top {
        b.add_cell("│", target_x, y);
        y += 1;
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", target_x, target_top);
    } else {
        b.add_arrow(Direction::Down, target_x, target_top);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let room = (source_x - target_x).abs() - 2;
    let label_x = if mw <= room {
        source_x.min(target_x) + (((source_x - target_x).abs() - mw) / 2).max(1)
    } else {
        target_x + 2
    };
    b.add_label(label_x, rail_y - mh, &t.label);
}

fn add_side_parallel(
    b: &mut Builder,
    rail_x: i32,
    target_approach: Option<NotePositionSideApproach>,
) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let start_x = from.left + from.width;
    let start_y = from.center_y;
    let end_y = match target_approach {
        Some(NotePositionSideApproach::Top) => to.top - 2,
        Some(NotePositionSideApproach::Bottom) => to.top + to.height + 1,
        None => to.center_y,
    };
    let step: i32 = if start_y <= end_y { 1 } else { -1 };
    right_departure(b, &from);
    b.hline(start_x, rail_x - 1, start_y, 1);
    b.add_cell(if step == 1 { "╮" } else { "╯" }, rail_x, start_y);
    let mut y = start_y + step;
    while y != end_y {
        b.add_cell("│", rail_x, y);
        y += step;
    }
    b.add_cell(if step == 1 { "╯" } else { "╮" }, rail_x, end_y);
    if let Some(ap) = target_approach {
        let target_x = inner_connector_x(&to, from.center_x);
        let mut x = rail_x - 1;
        while x > target_x {
            b.add_cell("─", x, end_y);
            x -= 1;
        }
        b.add_cell(
            if ap == NotePositionSideApproach::Top {
                "╭"
            } else {
                "╰"
            },
            target_x,
            end_y,
        );
        b.add_arrow(
            if ap == NotePositionSideApproach::Top {
                Direction::Down
            } else {
                Direction::Up
            },
            target_x,
            if ap == NotePositionSideApproach::Top {
                end_y + 1
            } else {
                end_y - 1
            },
        );
        if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
            b.add_point(to.left, to.top);
        }
        if !t.label.is_empty() {
            let (_, _, mh) = measure_state_transition_label(&t.label);
            b.add_label(
                rail_x + 2,
                ((start_y + to.center_y - mh + 1) / 2).max(0),
                &t.label,
            );
        }
        return;
    }
    let end_x = to.left + to.width;
    let mut x = rail_x - 1;
    while x > end_x {
        b.add_cell("─", x, end_y);
        x -= 1;
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("─", end_x, end_y);
    } else {
        b.add_arrow(Direction::Left, end_x, end_y);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if !t.label.is_empty() {
        let (_, _, mh) = measure_state_transition_label(&t.label);
        b.add_label(
            rail_x + 2,
            ((start_y + end_y - mh + 1) / 2).max(0),
            &t.label,
        );
    }
}

fn add_vertical_elbow(b: &mut Builder, has_reverse: bool, offset_connector: bool) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let top_to_bottom = from.center_y < to.center_y;
    let offset = if offset_connector {
        if top_to_bottom { -2 } else { 2 }
    } else {
        0
    };
    let start_x = inner_connector_x(&from, from.center_x + offset);
    let end_x = inner_connector_x(&to, to.center_x + offset);
    let start_y = if top_to_bottom {
        from.top + from.height
    } else {
        from.top - 1
    };
    let end_y = if top_to_bottom {
        to.top - 1
    } else {
        to.top + to.height
    };
    let vstep: i32 = if top_to_bottom { 1 } else { -1 };
    if top_to_bottom {
        bottom_departure(b, &from, start_x);
    } else {
        top_departure(b, &from, start_x);
    }
    let avail = ((end_y - start_y).abs() - 1).max(0);
    let bend_y = if start_x == end_x {
        end_y
    } else if top_to_bottom {
        end_y - vstep * 2.min(avail)
    } else {
        start_y
    };
    let target_len = (end_y - bend_y).abs();
    let has_target_approach = target_len > 0;
    if start_y != bend_y {
        b.vline(start_x, start_y, bend_y - vstep, vstep);
    }
    if start_x != end_x {
        let hstep: i32 = if start_x < end_x { 1 } else { -1 };
        b.add_cell(
            if top_to_bottom {
                if start_x < end_x { "╰" } else { "╯" }
            } else if start_x < end_x {
                "╭"
            } else {
                "╮"
            },
            start_x,
            bend_y,
        );
        let mut x = start_x + hstep;
        while x != end_x {
            b.add_cell("─", x, bend_y);
            x += hstep;
        }
        if has_target_approach {
            b.add_cell(
                if top_to_bottom {
                    if start_x < end_x { "╮" } else { "╭" }
                } else if start_x < end_x {
                    "╯"
                } else {
                    "╰"
                },
                end_x,
                bend_y,
            );
            for dist in 1..target_len {
                b.add_cell("│", end_x, bend_y + vstep * dist);
            }
        }
    }
    if b.route.base.target_is_hidden_marker {
        let ch = if has_target_approach || start_x == end_x {
            "│"
        } else if top_to_bottom {
            "┬"
        } else {
            "┴"
        };
        b.add_cell(ch, end_x, end_y);
    } else {
        b.add_arrow(
            if top_to_bottom {
                Direction::Down
            } else {
                Direction::Up
            },
            end_x,
            end_y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    if top_to_bottom {
        let left_label_x = start_x - mw - 2;
        let label_x = if from.width == 1 && (end_x - start_x).abs() >= mw + 2 {
            start_x.min(end_x) + ((end_x - start_x).abs() - mw) / 2
        } else if has_reverse || end_x < start_x {
            if left_label_x >= 0 {
                left_label_x
            } else {
                start_x + 4
            }
        } else {
            start_x + 2
        };
        b.add_label(
            label_x,
            if has_target_approach {
                (bend_y - mh).max(0)
            } else {
                (start_y + 1).min(end_y)
            },
            &t.label,
        );
    } else {
        let label_x = start_x.min(end_x) + (((end_x - start_x).abs() - mw) / 2).max(1);
        b.add_label(
            if start_x == end_x {
                start_x + 3
            } else {
                label_x
            },
            if has_target_approach {
                (bend_y - mh).max(0)
            } else {
                start_y.max(0)
            },
            &t.label,
        );
    }
}

fn add_vertical(b: &mut Builder) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let top_to_bottom = from.center_y <= to.center_y;
    let x = from.center_x;
    let start_y = if top_to_bottom {
        from.top + from.height
    } else {
        from.top - 1
    };
    let end_y = if top_to_bottom {
        to.top - 1
    } else {
        to.top + to.height
    };
    let step: i32 = if top_to_bottom { 1 } else { -1 };
    if top_to_bottom {
        bottom_departure(b, &from, x);
    } else {
        top_departure(b, &from, x);
    }
    if start_y != end_y {
        b.vline(x, start_y, end_y - step, step);
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", x, end_y);
    } else {
        b.add_arrow(
            if top_to_bottom {
                Direction::Down
            } else {
                Direction::Up
            },
            x,
            end_y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if !t.label.is_empty() {
        b.add_label(x + 2, start_y.min(end_y) + 1, &t.label);
    }
}

fn create_render_plan(route: RoutePlan) -> RenderPlan {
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
    note_bounds: &[super::layout::StateDiagramNoteBounds],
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
            &super::note::NoteBounds {
                left: nb.left,
                top: nb.top,
                width: nb.width,
                height: nb.height,
                center_y: nb.center_y,
                note: nb.note.clone(),
                connector: nb.connector.clone(),
            },
            &super::note::TargetBounds {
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

fn connection_direction(from: DiagramPoint, to: DiagramPoint) -> Direction {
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
    note_bounds: &[super::layout::StateDiagramNoteBounds],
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

fn body_safe_plan(
    plan: &RenderPlan,
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    note_bounds: &[super::layout::StateDiagramNoteBounds],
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
    let mut add = |x: i32, y: i32, map: &mut HashMap<String, (i32, i32)>| {
        map.insert(format!("{x}:{y}"), (x, y));
    };
    if let Some(l) = &plan.label {
        if !plan.path_repaired || label_distance_to_path(l.x, l.y, w, h, &plan.path) <= 4 {
            add(l.x, l.y, &mut map);
        }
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
    note_bounds: &[super::layout::StateDiagramNoteBounds],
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
                &super::note::NoteBounds {
                    left: nb.left,
                    top: nb.top,
                    width: nb.width,
                    height: nb.height,
                    center_y: nb.center_y,
                    note: nb.note.clone(),
                    connector: nb.connector.clone(),
                },
                &super::note::TargetBounds {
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
    note_bounds: &[super::layout::StateDiagramNoteBounds],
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
        let mut obstacle_claims: Vec<crate::merman::core::spatial::SpatialClaim> = route_obstacles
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
        let space_index = base_obstacles.add(&obstacle_claims).map_err(|e| e)?;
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
    note_bounds: &[super::layout::StateDiagramNoteBounds],
) -> Result<Vec<RenderPlan>, String> {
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
                &super::note::NoteBounds {
                    left: nb.left,
                    top: nb.top,
                    width: nb.width,
                    height: nb.height,
                    center_y: nb.center_y,
                    note: nb.note.clone(),
                    connector: nb.connector.clone(),
                },
                &super::note::TargetBounds {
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
    let mut space = SpatialIndex::empty().add(&claims).map_err(|e| e)?;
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
        let w = label
            .lines
            .iter()
            .map(|l| diagram_text_width(l))
            .max()
            .unwrap_or(0);
        let h = label.lines.len() as i32;
        let ekey = format!(
            "{}\u{0}{}",
            plan.route.base.transition.from, plan.route.base.transition.to
        );
        let needs_lane = endpoint_counts.get(&ekey).copied().unwrap_or(0) > 1;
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
        let corridor_bottom =
            corridor_top.map(|_| plan.path.iter().map(|p| p.y).max().unwrap_or(0));
        let strict_route_clearance = plan.path_repaired
            || matches!(plan.route.kind, RouteKind::SideParallel { .. })
            || needs_lane
            || corridor_top.is_some();
        let is_clear = |space: &SpatialIndex, x: i32, y: i32| -> bool {
            if x < 0 || y < 0 {
                return false;
            }
            if let Some(ct) = corridor_top {
                let cb = corridor_bottom.unwrap();
                if y < ct || y > cb {
                    return false;
                }
            }
            let claim = spatial_rect_claim(
                &format!("label:{plan_index}"),
                &format!("label:{plan_index}"),
                SpatialRole::Label,
                &crate::merman::core::geometry::DiagramBounds {
                    left: x,
                    top: y,
                    width: w,
                    height: h,
                    center_x: 0,
                    center_y: 0,
                },
            );
            let Ok(claim) = claim else { return false };
            let mut by_role: HashMap<SpatialRole, crate::merman::core::spatial::SpatialClearance> =
                HashMap::new();
            if state_pad > 0 {
                by_role.insert(
                    SpatialRole::Body,
                    crate::merman::core::spatial::SpatialClearance {
                        x: state_pad,
                        y: state_pad,
                    },
                );
            }
            by_role.insert(
                SpatialRole::Label,
                crate::merman::core::spatial::SpatialClearance { x: 1, y: 1 },
            );
            if strict_route_clearance {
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
        };
        let candidates = label_candidates(plan, w, h);
        let mut chosen: Option<(i32, i32)> = candidates.iter().copied().find(|(x, y)| {
            (!strict_route_clearance || label_distance_to_path(*x, *y, w, h, &plan.path) >= 2)
                && is_clear(&space, *x, *y)
        });
        let (mut x, mut y) =
            chosen.unwrap_or_else(|| candidates.first().copied().unwrap_or((label.x, label.y)));
        if chosen.is_none() {
            'search: for dist in 1..500 {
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
                        let pd = label_distance_to_path(cand_x, cand_y, w, h, &plan.path);
                        if pd < 2 || pd > 8 {
                            continue;
                        }
                        if !is_clear(&space, cand_x, cand_y) {
                            continue;
                        }
                        x = cand_x;
                        y = cand_y;
                        chosen = Some((x, y));
                        break 'search;
                    }
                }
            }
        }
        if !is_clear(&space, x, y) {
            'fallback: for dist in 1..500 {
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
                        if !is_clear(&space, cand_x, cand_y) {
                            continue;
                        }
                        x = cand_x;
                        y = cand_y;
                        break 'fallback;
                    }
                }
            }
        }
        if !is_clear(&space, x, y) {
            return Err(format!("Transition {ekey} has no clear label position"));
        }
        let claim = spatial_rect_claim(
            &format!("label:{plan_index}"),
            &format!("label:{plan_index}"),
            SpatialRole::Label,
            &crate::merman::core::geometry::DiagramBounds {
                left: x,
                top: y,
                width: w,
                height: h,
                center_x: 0,
                center_y: 0,
            },
        )
        .map_err(|e| e)?;
        space = space.add(&[claim]).map_err(|e| e)?;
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

pub fn create_state_transition_junction_plans(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    render_plans: &[RenderPlan],
) -> Vec<JunctionPlan> {
    let mut out = Vec::new();
    for state in &diagram.states {
        let is_choice = state.kind == StateKind::Choice;
        let is_marker = is_hidden_composite_marker(Some(state));
        if !is_choice && !is_marker {
            continue;
        }
        let Some(state_bounds) = bounds.get(&state.id).cloned() else {
            continue;
        };
        let mut connections: HashSet<Direction> = HashSet::new();
        let mut transitions: Vec<StateTransition> = Vec::new();
        for t in &diagram.transitions {
            let plan = render_plans.iter().find(|p| p.route.base.transition == *t);
            let mut connected = false;
            if t.to == state.id {
                if let (Some(j), Some(n)) = (
                    plan.and_then(|p| p.path.last()),
                    plan.and_then(|p| p.path.get(p.path.len().saturating_sub(2))),
                ) {
                    connections.insert(connection_direction(*j, *n));
                }
                connected = true;
            }
            if t.from == state.id {
                if let Some(p) = plan {
                    if let Some(n) = p.path.first() {
                        connections.insert(connection_direction(
                            DiagramPoint {
                                x: state_bounds.left,
                                y: state_bounds.top,
                            },
                            *n,
                        ));
                    }
                }
                connected = true;
            }
            if connected {
                transitions.push(t.clone());
            }
        }
        out.push(JunctionPlan {
            state: state.clone(),
            bounds: state_bounds,
            connections,
            transitions,
            is_choice,
        });
    }
    out
}
