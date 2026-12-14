//! Composite state bounds: margins, expansion for internal routing and notes, and separation from external states.

use super::{StateDiagramBoxBounds, StateDiagramLayout, StateDiagramNoteBounds, StateSize};
use crate::merman::core::geometry::DiagramPoint;
use crate::merman::core::text::diagram_text_width;
use crate::merman::state::routing::measure_state_transition_label;
use crate::merman::state::types::{
    StateComposite, StateDiagram, StateDiagramState, StateDirection, StateKind, StateNote,
    StateTransition,
};
use std::collections::{HashMap, HashSet};

pub(super) fn add_composite_bounds(diagram: &StateDiagram, layout: &mut StateDiagramLayout) {
    let mut states_by_parent: HashMap<String, Vec<String>> = HashMap::new();
    let mut comps_by_parent: HashMap<String, Vec<StateComposite>> = HashMap::new();
    for s in &diagram.states {
        if let Some(p) = &s.parent_id {
            states_by_parent
                .entry(p.clone())
                .or_default()
                .push(s.id.clone());
        }
    }
    for c in &diagram.composites {
        if let Some(p) = &c.parent_id {
            comps_by_parent
                .entry(p.clone())
                .or_default()
                .push(c.clone());
        }
    }
    fn add(
        layout: &mut StateDiagramLayout,
        comp: &StateComposite,
        states_by_parent: &HashMap<String, Vec<String>>,
        comps_by_parent: &HashMap<String, Vec<StateComposite>>,
        _diagram: &StateDiagram,
    ) {
        if layout.composite_bounds.contains_key(&comp.id) {
            return;
        }
        for child in comps_by_parent.get(&comp.id).cloned().unwrap_or_default() {
            add(layout, &child, states_by_parent, comps_by_parent, _diagram);
        }
        let mut child_ids: Vec<String> =
            states_by_parent.get(&comp.id).cloned().unwrap_or_default();
        child_ids.extend(
            comps_by_parent
                .get(&comp.id)
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|c| c.id.clone()),
        );
        let child_bounds: Vec<StateDiagramBoxBounds> = child_ids
            .iter()
            .filter_map(|id| layout.bounds.get(id).cloned())
            .collect();
        if child_bounds.is_empty() {
            return;
        }
        let left = child_bounds
            .iter()
            .map(|b| b.left)
            .min()
            .expect("child_bounds is non-empty")
            - 2;
        let top = child_bounds
            .iter()
            .map(|b| b.top)
            .min()
            .expect("child_bounds is non-empty")
            - 2;
        let right = child_bounds
            .iter()
            .map(|b| b.left + b.width)
            .max()
            .expect("child_bounds is non-empty")
            + 2;
        let bottom = child_bounds
            .iter()
            .map(|b| b.top + b.height)
            .max()
            .expect("child_bounds is non-empty")
            + 2;
        let width = (right - left).max(diagram_text_width(&comp.label) + 5);
        let bound = StateDiagramBoxBounds {
            id: comp.id.clone(),
            left,
            top,
            width,
            height: bottom - top,
            center_x: left + width / 2,
            center_y: top + (bottom - top) / 2,
        };
        layout
            .composite_bounds
            .insert(comp.id.clone(), bound.clone());
        layout.bounds.insert(comp.id.clone(), bound);
    }
    for comp in diagram.composites.clone() {
        add(layout, &comp, &states_by_parent, &comps_by_parent, diagram);
    }
}

pub(super) fn intersects(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    bound: &StateDiagramBoxBounds,
    padding: i32,
) -> bool {
    left < bound.left + bound.width + padding
        && left + width + padding > bound.left
        && top < bound.top + bound.height + padding
        && top + height + padding > bound.top
}
pub(super) fn create_note_bound(
    note: &StateNote,
    index: usize,
    left: i32,
    top: i32,
    size: &StateSize,
) -> StateDiagramNoteBounds {
    StateDiagramNoteBounds {
        id: format!("{}-note-{}", note.target, index),
        left,
        top,
        width: size.width,
        height: size.height,
        center_x: left + size.width / 2,
        center_y: top + size.height / 2,
        note: note.clone(),
        lines: size.lines.clone(),
        connector: None,
    }
}

pub(super) fn belongs_to_composite(
    id: &str,
    composite_id: &str,
    states_by_id: &HashMap<String, StateDiagramState>,
    comps_by_id: &HashMap<String, StateComposite>,
) -> bool {
    let mut parent = states_by_id
        .get(id)
        .and_then(|s| s.parent_id.clone())
        .or_else(|| comps_by_id.get(id).and_then(|c| c.parent_id.clone()));
    while let Some(p) = parent {
        if p == composite_id {
            return true;
        }
        parent = comps_by_id.get(&p).and_then(|c| c.parent_id.clone());
    }
    false
}

fn innermost_common_composite_id(
    t: &StateTransition,
    states_by_id: &HashMap<String, StateDiagramState>,
    comps_by_id: &HashMap<String, StateComposite>,
) -> Option<String> {
    let containers = |id: &str| -> Vec<String> {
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
    };
    let target: HashSet<String> = containers(&t.to).into_iter().collect();
    containers(&t.from)
        .into_iter()
        .find(|id| target.contains(id))
}

pub(super) fn enforce_composite_margins(
    diagram: &StateDiagram,
    composite_bounds: &mut indexmap::IndexMap<String, StateDiagramBoxBounds>,
) {
    let mut by_parent: HashMap<String, Vec<StateComposite>> = HashMap::new();
    for c in &diagram.composites {
        if let Some(p) = &c.parent_id {
            by_parent.entry(p.clone()).or_default().push(c.clone());
        }
    }
    fn expand(
        comp: &StateComposite,
        by_parent: &HashMap<String, Vec<StateComposite>>,
        bounds: &mut indexmap::IndexMap<String, StateDiagramBoxBounds>,
    ) -> Option<StateDiagramBoxBounds> {
        let mut bound = bounds.get(&comp.id)?.clone();
        let children: Vec<StateDiagramBoxBounds> = by_parent
            .get(&comp.id)
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|c| expand(c, by_parent, bounds))
            .collect();
        if children.is_empty() {
            return Some(bound);
        }
        bound.left = bound.left.min(
            children
                .iter()
                .map(|c| c.left - 2)
                .min()
                .expect("children is non-empty"),
        );
        bound.top = bound.top.min(
            children
                .iter()
                .map(|c| c.top - 2)
                .min()
                .expect("children is non-empty"),
        );
        let right = (bound.left + bound.width).max(
            children
                .iter()
                .map(|c| c.left + c.width + 2)
                .max()
                .expect("children is non-empty"),
        );
        let bottom = (bound.top + bound.height).max(
            children
                .iter()
                .map(|c| c.top + c.height + 2)
                .max()
                .expect("children is non-empty"),
        );
        bound.width = right - bound.left;
        bound.height = bottom - bound.top;
        bound.center_x = bound.left + bound.width / 2;
        bound.center_y = bound.top + bound.height / 2;
        bounds.insert(comp.id.clone(), bound.clone());
        Some(bound)
    }
    for c in diagram.composites.iter().filter(|c| c.parent_id.is_none()) {
        let c = c.clone();
        expand(&c, &by_parent, composite_bounds);
    }
}

pub(super) fn expand_composite_for_internal_routing(
    diagram: &StateDiagram,
    layout: &mut StateDiagramLayout,
) {
    if matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl) {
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
    for composite in diagram.composites.iter().rev().cloned().collect::<Vec<_>>() {
        let Some(mut bound) = layout.composite_bounds.get(&composite.id).cloned() else {
            continue;
        };
        let internal: Vec<StateTransition> = diagram
            .transitions
            .iter()
            .filter(|t| {
                t.from != t.to
                    && innermost_common_composite_id(t, &states_by_id, &comps_by_id).as_deref()
                        == Some(composite.id.as_str())
            })
            .cloned()
            .collect();
        let mut occ: HashMap<String, i32> = HashMap::new();
        let has_nested = diagram
            .composites
            .iter()
            .any(|c| c.parent_id.as_deref() == Some(composite.id.as_str()));
        let side_routes: Vec<StateTransition> = internal
            .into_iter()
            .filter(|t| {
                let (Some(from), Some(to)) = (
                    layout.bounds.get(&t.from).cloned(),
                    layout.bounds.get(&t.to).cloned(),
                ) else {
                    return false;
                };
                let key = format!("{}\u{0}{}", t.from, t.to);
                let occurrence = occ.get(&key).copied().unwrap_or(0);
                occ.insert(key, occurrence + 1);
                let fp = states_by_id.get(&t.from).and_then(|s| s.parent_id.clone());
                let tp = states_by_id.get(&t.to).and_then(|s| s.parent_id.clone());
                occurrence > 0
                    || (from.center_y > to.center_y && (!has_nested || from.left - 1 <= bound.left))
                    || (fp != tp
                        && (from.center_x != to.center_x
                            || states_by_id
                                .get(&t.from)
                                .is_some_and(|s| s.kind != StateKind::State)
                            || states_by_id
                                .get(&t.to)
                                .is_some_and(|s| s.kind != StateKind::State)))
            })
            .collect();
        if side_routes.is_empty() {
            continue;
        }
        let mut rights: Vec<i32> = Vec::new();
        for s in &diagram.states {
            if belongs_to_composite(&s.id, &composite.id, &states_by_id, &comps_by_id)
                && let Some(b) = layout.bounds.get(&s.id)
            {
                rights.push(b.left + b.width);
            }
        }
        for c in &diagram.composites {
            if c.parent_id.as_deref() == Some(composite.id.as_str())
                && let Some(b) = layout.composite_bounds.get(&c.id)
            {
                rights.push(b.left + b.width);
            }
        }
        let child_right = rights.iter().max().copied().unwrap_or(bound.left);
        let label_w = side_routes
            .iter()
            .map(|t| measure_state_transition_label(&t.label).1)
            .max()
            .unwrap_or(0);
        let right = child_right + label_w + side_routes.len() as i32 * 3 + 6;
        if right <= bound.left + bound.width {
            continue;
        }
        bound.width = right - bound.left;
        bound.center_x = bound.left + bound.width / 2;
        layout
            .composite_bounds
            .insert(composite.id.clone(), bound.clone());
        layout.bounds.insert(composite.id.clone(), bound);
    }
    enforce_composite_margins(diagram, &mut layout.composite_bounds);
    // Keep bounds map in sync for composite entries.
    for (id, b) in layout.composite_bounds.clone() {
        layout.bounds.insert(id, b);
    }
}

pub(super) fn expand_composite_for_notes(diagram: &StateDiagram, layout: &mut StateDiagramLayout) {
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
    for composite in diagram.composites.iter().rev().cloned().collect::<Vec<_>>() {
        let Some(mut bound) = layout.composite_bounds.get(&composite.id).cloned() else {
            continue;
        };
        let descendant_notes: Vec<StateDiagramNoteBounds> = layout
            .note_bounds
            .iter()
            .filter(|nb| {
                belongs_to_composite(&nb.note.target, &composite.id, &states_by_id, &comps_by_id)
            })
            .cloned()
            .collect();
        if descendant_notes.is_empty() {
            continue;
        }
        let mut conn_pts: Vec<DiagramPoint> = Vec::new();
        for nb in &descendant_notes {
            if let Some(c) = &nb.connector {
                conn_pts.extend(c.points.iter().cloned());
            }
        }
        let left = bound
            .left
            .min(
                descendant_notes
                    .iter()
                    .map(|n| n.left - 2)
                    .min()
                    .unwrap_or(bound.left),
            )
            .min(conn_pts.iter().map(|p| p.x - 1).min().unwrap_or(bound.left));
        let top = bound
            .top
            .min(
                descendant_notes
                    .iter()
                    .map(|n| n.top - 1)
                    .min()
                    .unwrap_or(bound.top),
            )
            .min(conn_pts.iter().map(|p| p.y - 1).min().unwrap_or(bound.top));
        let right = (bound.left + bound.width)
            .max(
                descendant_notes
                    .iter()
                    .map(|n| n.left + n.width + 2)
                    .max()
                    .unwrap_or(0),
            )
            .max(conn_pts.iter().map(|p| p.x + 2).max().unwrap_or(0));
        let bottom = (bound.top + bound.height)
            .max(
                descendant_notes
                    .iter()
                    .map(|n| n.top + n.height + 1)
                    .max()
                    .unwrap_or(0),
            )
            .max(conn_pts.iter().map(|p| p.y + 2).max().unwrap_or(0));
        bound.left = left;
        bound.top = top;
        bound.width = (right - left).max(diagram_text_width(&composite.label) + 5);
        bound.height = bottom - top;
        bound.center_x = bound.left + bound.width / 2;
        bound.center_y = bound.top + bound.height / 2;
        layout
            .composite_bounds
            .insert(composite.id.clone(), bound.clone());
        layout.bounds.insert(composite.id.clone(), bound);
    }
}

pub fn separate_external_bounds_from_composites(
    diagram: &StateDiagram,
    layout: &mut StateDiagramLayout,
) -> bool {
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
    let mut shifted = false;
    for composite in diagram.composites.clone() {
        let Some(comp_bound) = layout.composite_bounds.get(&composite.id).cloned() else {
            continue;
        };
        for state in diagram.states.clone() {
            if belongs_to_composite(&state.id, &composite.id, &states_by_id, &comps_by_id) {
                continue;
            }
            let Some(bound) = layout.bounds.get(&state.id).cloned() else {
                continue;
            };
            if !intersects(
                bound.left,
                bound.top,
                bound.width,
                bound.height,
                &comp_bound,
                0,
            ) {
                continue;
            }
            let dx = comp_bound.left + comp_bound.width + 4 - bound.left;
            if dx <= 0 {
                continue;
            }
            let threshold = bound.left;
            let mut to_shift_states: Vec<String> = Vec::new();
            for cand in &diagram.states {
                if belongs_to_composite(&cand.id, &composite.id, &states_by_id, &comps_by_id) {
                    continue;
                }
                if let Some(cb) = layout.bounds.get(&cand.id)
                    && cb.left >= threshold
                {
                    to_shift_states.push(cand.id.clone());
                }
            }
            let mut to_shift_comps: Vec<String> = Vec::new();
            for cand in &diagram.composites {
                if cand.id == composite.id
                    || belongs_to_composite(&cand.id, &composite.id, &states_by_id, &comps_by_id)
                {
                    continue;
                }
                if let Some(cb) = layout.composite_bounds.get(&cand.id)
                    && cb.left >= threshold
                {
                    to_shift_comps.push(cand.id.clone());
                }
            }
            let shift_set: HashSet<String> = to_shift_states.iter().cloned().collect();
            for id in &to_shift_states {
                if let Some(b) = layout.bounds.get_mut(id) {
                    b.translate(dx, 0);
                }
            }
            for id in &to_shift_comps {
                if let Some(b) = layout.composite_bounds.get_mut(id) {
                    b.translate(dx, 0);
                }
                if let Some(b) = layout.bounds.get_mut(id) {
                    b.translate(dx, 0);
                }
            }
            for nb in layout.note_bounds.iter_mut() {
                let target_id = nb.note.target.clone();
                if shift_set.contains(&target_id) {
                    nb.translate(dx, 0);
                }
            }
            shifted = true;
        }
    }
    shifted
}
