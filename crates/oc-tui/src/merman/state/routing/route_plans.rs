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

    let allocate_side_rail = |t: &StateTransition,
                              side_rail_lanes: &mut HashMap<String, i32>,
                              next_side_rail: &mut i32|
     -> i32 {
        if let Some(cid) = innermost_common_composite(diagram, t)
            && let Some(comp) = bounds.get(&cid)
        {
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
