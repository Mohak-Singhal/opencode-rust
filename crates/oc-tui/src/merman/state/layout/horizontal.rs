//! The horizontal layout and composite expansion for feedback and internal transitions.

use super::composites::{belongs_to_composite, enforce_composite_margins, intersects};
use super::ranks::{compute_main_path, compute_ranks, state_size};
use super::{
    StateDiagramBoxBounds, StateDiagramLayout, StateDiagramLayoutOptions, StateSize, empty_layout,
    shift_bounds,
};
use crate::merman::core::geometry::DiagramPoint;
use crate::merman::core::text::diagram_text_width;
use crate::merman::state::routing::{
    RenderPlan, is_state_horizontal_feedback, measure_state_transition_label,
};
use crate::merman::state::types::{
    StateComposite, StateDiagram, StateDiagramState, StateDirection, StateKind,
};
use std::collections::{HashMap, HashSet};

pub(super) fn create_horizontal_layout(
    diagram: &StateDiagram,
    options: &StateDiagramLayoutOptions,
) -> StateDiagramLayout {
    let sizes: indexmap::IndexMap<String, StateSize> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), state_size(s)))
        .collect();
    let mut bounds: indexmap::IndexMap<String, StateDiagramBoxBounds> = indexmap::IndexMap::new();
    let states_by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let main_path = compute_main_path(diagram);
    let main_ids: HashSet<String> = main_path.iter().cloned().collect();
    let main_index: HashMap<String, usize> = main_path
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i))
        .collect();
    let baseline_y = diagram
        .transitions
        .iter()
        .map(|t| measure_state_transition_label(&t.label).2)
        .max()
        .unwrap_or(0)
        .max(1);
    let default_gap = options.min_state_gap + 8;
    let mut x = 0i32;
    for (index, id) in main_path.iter().enumerate() {
        let (Some(state), Some(size)) = (states_by_id.get(id), sizes.get(id)) else {
            continue;
        };
        let top = if state.kind == StateKind::State {
            baseline_y - size.height / 2
        } else {
            baseline_y
        };
        bounds.insert(
            id.clone(),
            StateDiagramBoxBounds::new(id, x, top, size.width, size.height),
        );
        let next_id = main_path.get(index + 1);
        let adj_w = diagram
            .transitions
            .iter()
            .filter(|t| &t.from == id && next_id.is_some_and(|n| &t.to == n))
            .map(|t| measure_state_transition_label(&t.label).1)
            .max()
            .unwrap_or(0);
        let crosses = next_id.is_some_and(|n| {
            states_by_id.get(id).and_then(|s| s.parent_id.clone())
                != states_by_id.get(n).and_then(|s| s.parent_id.clone())
        });
        x += size.width + default_gap.max(adj_w + if crosses { 6 } else { 2 });
    }
    let mut branches_by_parent: HashMap<String, Vec<String>> = HashMap::new();
    let mut parent_order: Vec<String> = Vec::new();
    for t in &diagram.transitions {
        if !main_ids.contains(&t.from) || main_ids.contains(&t.to) {
            continue;
        }
        if !branches_by_parent.contains_key(&t.from) {
            parent_order.push(t.from.clone());
        }
        let list = branches_by_parent.entry(t.from.clone()).or_default();
        if !list.contains(&t.to) {
            list.push(t.to.clone());
        }
    }
    for parent_id in &parent_order {
        let branch_ids = branches_by_parent[parent_id].clone();
        let Some(parent) = bounds.get(parent_id).cloned() else {
            continue;
        };
        let branch_gap = default_gap;
        let total_w: i32 = branch_ids
            .iter()
            .filter_map(|id| sizes.get(id))
            .map(|s| s.width)
            .sum::<i32>()
            + (branch_ids.len().saturating_sub(1) as i32 * branch_gap).max(0);
        let parent_index = main_index.get(parent_id).copied();
        let join_ids: Vec<Option<String>> = branch_ids
            .iter()
            .map(|id| {
                diagram
                    .transitions
                    .iter()
                    .find(|t| {
                        &t.from == id
                            && main_ids.contains(&t.to)
                            && parent_index.is_some_and(|pi| {
                                main_index.get(&t.to).copied().unwrap_or(0) > pi + 1
                            })
                    })
                    .map(|t| t.to.clone())
            })
            .collect();
        let common_join =
            if !join_ids.is_empty() && join_ids.iter().all(|j| j.is_some() && *j == join_ids[0]) {
                join_ids[0].clone()
            } else {
                None
            };
        let parallel_lane = if common_join.is_some() {
            parent_index
                .and_then(|pi| main_path.get(pi + 1))
                .and_then(|id| bounds.get(id).cloned())
        } else {
            None
        };
        let mut left = parallel_lane
            .as_ref()
            .map(|b| b.center_x)
            .unwrap_or(parent.center_x)
            - total_w / 2;
        for bid in &branch_ids {
            if bounds.contains_key(bid) {
                continue;
            }
            let Some(size) = sizes.get(bid) else { continue };
            let top = available_state_top(
                &bounds.values().cloned().collect::<Vec<_>>(),
                left,
                baseline_y + if parallel_lane.is_some() { 6 } else { 5 },
                size.width,
                size.height,
            );
            bounds.insert(
                bid.clone(),
                StateDiagramBoxBounds::new(bid, left, top, size.width, size.height),
            );
            left += size.width + branch_gap;
        }
    }
    let ranks = compute_ranks(diagram);
    let mut fallback: Vec<StateDiagramState> = diagram
        .states
        .iter()
        .filter(|s| !bounds.contains_key(&s.id))
        .cloned()
        .collect();
    fallback.sort_by_key(|s| ranks.get(&s.id).copied().unwrap_or(0));
    for state in &fallback {
        let size = sizes
            .get(&state.id)
            .expect("sizes has an entry for every state")
            .clone();
        let top = baseline_y + 5;
        let rank = ranks.get(&state.id).copied().unwrap_or(bounds.len() as i32);
        let mut left = rank * (size.width + default_gap);
        loop {
            let collision = bounds
                .values()
                .find(|b| {
                    left < b.left + b.width + default_gap
                        && left + size.width + default_gap > b.left
                        && top < b.top + b.height
                        && top + size.height > b.top
                })
                .cloned();
            match collision {
                None => break,
                Some(c) => left = c.left + c.width + default_gap,
            }
        }
        bounds.insert(
            state.id.clone(),
            StateDiagramBoxBounds::new(&state.id, left, top, size.width, size.height),
        );
    }
    let min_x = bounds.values().map(|b| b.left).min().unwrap_or(0).min(0);
    if min_x < 0 {
        for b in bounds.values_mut() {
            b.left -= min_x;
            b.center_x -= min_x;
        }
    }
    if diagram.direction == StateDirection::Rl {
        let right = bounds
            .values()
            .map(|b| b.left + b.width)
            .max()
            .unwrap_or(0)
            .max(0);
        for b in bounds.values_mut() {
            b.left = right - b.left - b.width;
            b.center_x = b.left + b.width / 2;
        }
        let gutter = diagram
            .transitions
            .iter()
            .filter_map(|t| {
                let from = bounds.get(&t.from)?;
                let to = bounds.get(&t.to)?;
                if from.center_y != to.center_y {
                    Some(measure_state_transition_label(&t.label).1 + 2)
                } else {
                    None
                }
            })
            .max()
            .unwrap_or(0)
            .max(0);
        if gutter > 0 {
            let mut vals: Vec<StateDiagramBoxBounds> = bounds.values().cloned().collect();
            shift_bounds(&mut vals, gutter, 0);
            for b in vals {
                bounds.insert(b.id.clone(), b);
            }
        }
    }
    empty_layout(bounds, sizes)
}

fn available_state_top(
    bounds_list: &[StateDiagramBoxBounds],
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> i32 {
    let mut available = top;
    loop {
        let collision = bounds_list
            .iter()
            .find(|b| intersects(left, available, width, height, b, 0));
        match collision {
            None => return available,
            Some(c) => available = c.top + c.height + 3,
        }
    }
}

pub fn expand_composite_bounds_for_feedback(
    diagram: &StateDiagram,
    bounds: &indexmap::IndexMap<String, StateDiagramBoxBounds>,
    composite_bounds: &mut indexmap::IndexMap<String, StateDiagramBoxBounds>,
    feedback_lane_y: i32,
) {
    if !matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl) {
        return;
    }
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
    for comp in &diagram.composites {
        let Some(mut bound) = composite_bounds.get(&comp.id).cloned() else {
            continue;
        };
        let has_feedback = diagram.transitions.iter().any(|t| {
            if !belongs_to_composite(&t.from, &comp.id, &states_by_id, &comps_by_id) {
                return false;
            }
            if !belongs_to_composite(&t.to, &comp.id, &states_by_id, &comps_by_id) {
                return false;
            }
            let (Some(f), Some(to)) = (bounds.get(&t.from), bounds.get(&t.to)) else {
                return false;
            };
            is_state_horizontal_feedback(diagram.direction, f, to)
        });
        if !has_feedback {
            continue;
        }
        let bottom = (bound.top + bound.height).max(feedback_lane_y + 2);
        bound.height = bottom - bound.top;
        bound.center_y = bound.top + bound.height / 2;
        composite_bounds.insert(comp.id.clone(), bound);
    }
}

pub fn expand_composite_bounds_for_internal_transitions(
    diagram: &StateDiagram,
    composite_bounds: &mut indexmap::IndexMap<String, StateDiagramBoxBounds>,
    plans: &[RenderPlan],
) {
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
    for comp in diagram.composites.clone() {
        let Some(mut bound) = composite_bounds.get(&comp.id).cloned() else {
            continue;
        };
        let internal: Vec<&RenderPlan> = plans
            .iter()
            .filter(|p| {
                belongs_to_composite(
                    &p.route.base.transition.from,
                    &comp.id,
                    &states_by_id,
                    &comps_by_id,
                ) && belongs_to_composite(
                    &p.route.base.transition.to,
                    &comp.id,
                    &states_by_id,
                    &comps_by_id,
                )
            })
            .collect();
        let mut occupied: Vec<DiagramPoint> = Vec::new();
        for p in &internal {
            for c in &p.cells {
                occupied.push(DiagramPoint { x: c.x(), y: c.y() });
            }
            if let Some(l) = &p.label {
                for (row, line) in l.lines.iter().enumerate() {
                    for col in 0..diagram_text_width(line) {
                        occupied.push(DiagramPoint {
                            x: l.x + col,
                            y: l.y + row as i32,
                        });
                    }
                }
            }
        }
        if occupied.is_empty() {
            continue;
        }
        let left = bound.left.min(
            occupied
                .iter()
                .map(|p| p.x)
                .min()
                .expect("occupied is non-empty")
                - 1,
        );
        let top = bound.top.min(
            occupied
                .iter()
                .map(|p| p.y)
                .min()
                .expect("occupied is non-empty")
                - 1,
        );
        let right = (bound.left + bound.width).max(
            occupied
                .iter()
                .map(|p| p.x)
                .max()
                .expect("occupied is non-empty")
                + 2,
        );
        let bottom = (bound.top + bound.height).max(
            occupied
                .iter()
                .map(|p| p.y)
                .max()
                .expect("occupied is non-empty")
                + 2,
        );
        bound.left = left;
        bound.top = top;
        bound.width = right - left;
        bound.height = bottom - top;
        bound.center_x = bound.left + bound.width / 2;
        bound.center_y = bound.top + bound.height / 2;
        composite_bounds.insert(comp.id.clone(), bound);
    }
    enforce_composite_margins(diagram, composite_bounds);
}
