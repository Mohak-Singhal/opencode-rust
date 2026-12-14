//! `createStateTransitionRoutePlans`: choosing a route kind for every visible transition.

use super::planning::{
    FeedbackSide, bottom_approach_x, containing_composites, create_feedback_allocations,
    has_opposing_top_connector, has_vertical_corridor, horizontal_corridor_crosses,
    innermost_common_composite, side_parallel_target_approach, vertical_corridor_crosses,
};
use super::{
    RouteBase, RouteKind, RoutePlan, has_reverse_visible, is_state_horizontal_feedback,
    measure_state_transition_label,
};
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;
use crate::merman::state::types::{StateDiagramState, StateDirection, StateKind, StateTransition};
use crate::merman::state::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use std::collections::HashMap;

/// Rail allocation shared by all transitions of one diagram.
struct Rails<'d> {
    diagram: &'d StateVisibleDiagram,
    bounds: &'d indexmap::IndexMap<String, BoxBounds>,
    ell_gap: i32,
    next_side_rail: i32,
    side_rail_lanes: HashMap<String, i32>,
    next_bottom_rail: i32,
}

impl Rails<'_> {
    fn allocate_side_rail(&mut self, t: &StateTransition) -> i32 {
        let (diagram, bounds) = (self.diagram, self.bounds);
        if let Some(cid) = innermost_common_composite(diagram, t)
            && let Some(comp) = bounds.get(&cid)
        {
            let lane = *self.side_rail_lanes.get(&cid).unwrap_or(&0);
            self.side_rail_lanes.insert(cid.clone(), lane + 1);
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
        let rail = self.next_side_rail;
        self.next_side_rail += 3;
        rail
    }

    /// A side-parallel route on the next free side rail.
    fn side(&mut self, t: &StateTransition, from: &BoxBounds, to: &BoxBounds) -> RouteKind {
        let rail_x = self.allocate_side_rail(t);
        RouteKind::SideParallel {
            rail_x,
            target_approach: side_parallel_target_approach(
                self.diagram,
                t,
                from,
                to,
                self.bounds,
                rail_x,
            ),
        }
    }

    /// A bottom-parallel route on the next free bottom rail.
    fn bottom(&mut self, t: &StateTransition, from: &BoxBounds, to: &BoxBounds) -> RouteKind {
        let rail_y = self.next_bottom_rail;
        self.next_bottom_rail += self.ell_gap;
        RouteKind::BottomParallel {
            rail_y,
            approach_x: bottom_approach_x(self.diagram, t, from, to, self.bounds, rail_y),
        }
    }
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
    let next_side_rail = bounds
        .values()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0)
        + 3;
    let allocations =
        create_feedback_allocations(diagram, bounds, feedback_lane_y, ell_gap, feedback_top_y);
    let next_bottom_rail = (feedback_lane_y - ell_gap).max(
        allocations
            .values()
            .filter(|a| a.side == FeedbackSide::Bottom)
            .map(|a| a.rail_y)
            .max()
            .unwrap_or(i32::MIN / 2),
    ) + ell_gap;
    let mut rails = Rails {
        diagram,
        bounds,
        ell_gap,
        next_side_rail,
        side_rail_lanes: HashMap::new(),
        next_bottom_rail,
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
        let horizontal = matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl);
        let kind = if let Some(alloc) = allocations.get(&ti) {
            if alloc.side == FeedbackSide::Bottom {
                RouteKind::BottomFeedback {
                    rail_y: alloc.rail_y,
                    approach_x: bottom_approach_x(diagram, t, &from, &to, bounds, alloc.rail_y),
                }
            } else {
                RouteKind::TopFeedback {
                    rail_y: alloc.rail_y,
                }
            }
        } else if parallel_index > 0 {
            if from.center_y == to.center_y {
                rails.bottom(t, &from, &to)
            } else {
                rails.side(t, &from, &to)
            }
        } else if !horizontal {
            vertical_flow_kind(&mut rails, &states_by_id, t, &from, &to)
        } else {
            horizontal_flow_kind(&mut rails, t, &from, &to, feedback_lane_y)
        };
        plans.push(RoutePlan { base, kind });
    }
    plans
}

/// Route kind of a first (non-parallel, non-allocated) transition in a TB/BT diagram.
fn vertical_flow_kind(
    rails: &mut Rails,
    states_by_id: &HashMap<String, StateDiagramState>,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
) -> RouteKind {
    let (diagram, bounds) = (rails.diagram, rails.bounds);
    let from_parent = states_by_id.get(&t.from).and_then(|s| s.parent_id.clone());
    let to_parent = states_by_id.get(&t.to).and_then(|s| s.parent_id.clone());
    if from_parent.is_some() && to_parent.is_some() && from_parent != to_parent {
        return rails.side(t, from, to);
    }
    if vertical_corridor_crosses(diagram, t, from, to, bounds) {
        return rails.side(t, from, to);
    }
    let vertical_feedback = if diagram.direction == StateDirection::Bt {
        from.center_y < to.center_y
    } else {
        from.center_y > to.center_y
    };
    if vertical_feedback {
        return rails.side(t, from, to);
    }
    if from.center_y == to.center_y {
        if has_reverse_visible(diagram, t) && from.center_x > to.center_x {
            return rails.bottom(t, from, to);
        }
        return RouteKind::HorizontalForward {
            left_to_right: from.center_x <= to.center_x,
        };
    }
    if !has_vertical_corridor(from, to) {
        return rails.side(t, from, to);
    }
    if from.center_x != to.center_x {
        RouteKind::VerticalElbow {
            has_reverse: false,
            offset_connector: false,
        }
    } else {
        RouteKind::Vertical
    }
}

/// Route kind of a first (non-parallel, non-allocated) transition in an LR/RL diagram.
fn horizontal_flow_kind(
    rails: &mut Rails,
    t: &StateTransition,
    from: &BoxBounds,
    to: &BoxBounds,
    feedback_lane_y: i32,
) -> RouteKind {
    let (diagram, bounds) = (rails.diagram, rails.bounds);
    let feedback = is_state_horizontal_feedback(diagram.direction, from, to);
    if from.center_y != to.center_y {
        if !has_vertical_corridor(from, to) {
            return rails.side(t, from, to);
        }
        if from.center_y > to.center_y && feedback {
            return RouteKind::BottomFeedback {
                rail_y: feedback_lane_y,
                approach_x: bottom_approach_x(diagram, t, from, to, bounds, feedback_lane_y),
            };
        }
        let has_rev = has_reverse_visible(diagram, t);
        let offset = has_rev || has_opposing_top_connector(diagram, t, bounds);
        return RouteKind::VerticalElbow {
            has_reverse: has_rev,
            offset_connector: offset,
        };
    }
    if feedback {
        return RouteKind::BottomFeedback {
            rail_y: feedback_lane_y,
            approach_x: bottom_approach_x(diagram, t, from, to, bounds, feedback_lane_y),
        };
    }
    if horizontal_corridor_crosses(diagram, t, from, to, bounds) {
        return rails.bottom(t, from, to);
    }
    RouteKind::HorizontalForward {
        left_to_right: from.center_x <= to.center_x,
    }
}
