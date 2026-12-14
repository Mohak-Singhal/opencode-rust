//! Route-planning helpers: feedback rail allocation, corridor and claim checks, approach selection, and composite containment.

use super::{NotePositionSideApproach, is_state_horizontal_feedback};
use crate::merman::core::geometry::DiagramPoint;
use crate::merman::core::spatial::{
    SpatialIndex, SpatialRole, spatial_path_claim, spatial_rect_claim,
};
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;
use crate::merman::state::types::{
    StateComposite, StateDiagramState, StateDirection, StateTransition,
};
use crate::merman::state::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum FeedbackSide {
    Bottom,
    Top,
}
#[derive(Clone, Debug)]
pub(super) struct FeedbackAlloc {
    pub(super) side: FeedbackSide,
    pub(super) rail_y: i32,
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

pub(super) fn create_feedback_allocations(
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
        sided
            .get_mut(&side)
            .expect("sided holds both feedback sides")
            .push(interval.clone());
    }
    for (side, list) in [
        (
            FeedbackSide::Bottom,
            sided
                .remove(&FeedbackSide::Bottom)
                .expect("sided holds both feedback sides"),
        ),
        (
            FeedbackSide::Top,
            sided
                .remove(&FeedbackSide::Top)
                .expect("sided holds both feedback sides"),
        ),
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

pub(super) fn has_opposing_top_connector(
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

pub(super) fn vertical_corridor_crosses(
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
pub(super) fn has_vertical_corridor(from: &BoxBounds, to: &BoxBounds) -> bool {
    if from.center_y < to.center_y {
        from.top + from.height < to.top
    } else {
        from.top > to.top + to.height
    }
}

pub(super) fn rect_claim(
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
pub(super) fn path_claim(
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

pub(super) fn horizontal_corridor_crosses(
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

pub(super) fn bottom_approach_x(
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

pub(super) fn inner_connector_x(b: &BoxBounds, preferred: i32) -> i32 {
    if b.width <= 2 {
        return b.center_x;
    }
    (b.left + 1).max((b.left + b.width - 2).min(preferred))
}

pub(super) fn side_parallel_target_approach(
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

pub(super) fn containing_composites(diagram: &StateVisibleDiagram, id: &str) -> Vec<String> {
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
pub(super) fn innermost_common_composite(
    diagram: &StateVisibleDiagram,
    t: &StateTransition,
) -> Option<String> {
    let target: HashSet<String> = containing_composites(diagram, &t.to).into_iter().collect();
    containing_composites(diagram, &t.from)
        .into_iter()
        .find(|id| target.contains(id))
}
