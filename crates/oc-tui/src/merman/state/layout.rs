//! Port of upstream `state/layout.ts`.
use super::routing::{
    RenderPlan, create_state_transition_render_plans, has_reverse_transition,
    is_state_horizontal_feedback, measure_state_transition_label,
};
use super::search::{
    StateSearchBudget, StateSearchSpace, create_state_search_budget, create_state_search_space,
    find_state_manhattan_path,
};
use super::types::*;
use crate::merman::core::geometry::{
    DiagramBounds, DiagramPoint, orthogonal_path_points, translate_diagram_bounds,
};
use crate::merman::core::spatial::{
    SpatialIndex, SpatialRole, spatial_path_claim, spatial_rect_claim,
};
use crate::merman::core::text::{
    diagram_text_width, measure_diagram_text_box, split_diagram_lines,
};
use std::collections::{HashMap, HashSet};

const MAX_STRICT_NOTE_PLACEMENTS: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDiagramBoxBounds {
    pub id: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
}
impl StateDiagramBoxBounds {
    pub fn new(id: &str, left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            id: id.to_string(),
            left,
            top,
            width,
            height,
            center_x: left + width / 2,
            center_y: top + height / 2,
        }
    }
    pub fn rect(&self) -> DiagramBounds {
        DiagramBounds {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            center_x: self.center_x,
            center_y: self.center_y,
        }
    }
    pub fn translate(&mut self, dx: i32, dy: i32) {
        let mut r = self.rect();
        translate_diagram_bounds(&mut r, dx, dy);
        self.left = r.left;
        self.top = r.top;
        self.center_x = r.center_x;
        self.center_y = r.center_y;
    }
}
impl crate::merman::core::geometry::BoundsLike for StateDiagramBoxBounds {
    fn bounds_rect(&self) -> DiagramBounds {
        self.rect()
    }
}
pub type BoxBounds = StateDiagramBoxBounds;

#[derive(Clone, Debug)]
pub struct StateSize {
    pub width: i32,
    pub height: i32,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct StateDiagramNoteBounds {
    pub id: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub note: StateNote,
    pub lines: Vec<String>,
    pub connector: Option<super::note::StateDiagramNoteConnector>,
}
impl StateDiagramNoteBounds {
    pub fn rect(&self) -> DiagramBounds {
        DiagramBounds {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            center_x: self.center_x,
            center_y: self.center_y,
        }
    }
    pub fn translate(&mut self, dx: i32, dy: i32) {
        self.left += dx;
        self.top += dy;
        self.center_x += dx;
        self.center_y += dy;
        if let Some(c) = &mut self.connector {
            c.connector_y += dy;
            for p in c.points.iter_mut() {
                p.x += dx;
                p.y += dy;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct StateDiagramLayout {
    pub bounds: indexmap::IndexMap<String, StateDiagramBoxBounds>,
    pub sizes: indexmap::IndexMap<String, StateSize>,
    pub composite_bounds: indexmap::IndexMap<String, StateDiagramBoxBounds>,
    pub note_bounds: Vec<StateDiagramNoteBounds>,
}

#[derive(Clone, Debug)]
pub struct StateDiagramLayoutOptions {
    pub min_state_gap: i32,
    pub search_budget: Option<StateSearchBudget>,
}

fn compute_ranks(diagram: &StateDiagram) -> indexmap::IndexMap<String, i32> {
    let mut ranks: indexmap::IndexMap<String, i32> = indexmap::IndexMap::new();
    let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
    for t in &diagram.transitions {
        outgoing
            .entry(t.from.clone())
            .or_default()
            .push(t.to.clone());
    }
    let first = diagram
        .states
        .iter()
        .find(|s| s.kind == StateKind::Start)
        .map(|s| s.id.clone())
        .or_else(|| diagram.states.first().map(|s| s.id.clone()));
    let Some(first) = first else { return ranks };
    ranks.insert(first.clone(), 0);
    let mut queue = vec![first];
    let mut qi = 0;
    while qi < queue.len() {
        let id = queue[qi].clone();
        qi += 1;
        let rank = ranks.get(&id).copied().unwrap_or(0);
        for to in outgoing.get(&id).cloned().unwrap_or_default() {
            let nr = rank + 1;
            if ranks.get(&to).copied().unwrap_or(i32::MAX) <= nr {
                continue;
            }
            ranks.insert(to.clone(), nr);
            queue.push(to);
        }
    }
    for s in &diagram.states {
        if !ranks.contains_key(&s.id) {
            let v = ranks.len() as i32;
            ranks.insert(s.id.clone(), v);
        }
    }
    ranks
}

fn outgoing_transitions(diagram: &StateDiagram) -> HashMap<String, Vec<StateTransition>> {
    let mut m: HashMap<String, Vec<StateTransition>> = HashMap::new();
    for t in &diagram.transitions {
        m.entry(t.from.clone()).or_default().push(t.clone());
    }
    m
}
fn reaches(outgoing: &HashMap<String, Vec<StateTransition>>, from: &str, target: &str) -> bool {
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        for t in outgoing.get(&id).cloned().unwrap_or_default() {
            stack.push(t.to);
        }
    }
    false
}
fn compute_main_path(diagram: &StateDiagram) -> Vec<String> {
    let outgoing = outgoing_transitions(diagram);
    let by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let start = diagram
        .states
        .iter()
        .find(|s| s.kind == StateKind::Start)
        .map(|s| s.id.clone())
        .or_else(|| diagram.states.first().map(|s| s.id.clone()));
    let Some(start) = start else { return vec![] };
    let mut path = vec![start.clone()];
    let mut visited: HashSet<String> = [start.clone()].into_iter().collect();
    let mut current = start;
    loop {
        let cands: Vec<StateTransition> = outgoing
            .get(&current)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !visited.contains(&t.to))
            .collect();
        if cands.is_empty() {
            break;
        }
        let next = cands
            .iter()
            .find(|t| by_id.get(&t.to).is_some_and(|s| s.kind == StateKind::End))
            .or_else(|| cands.iter().find(|t| !reaches(&outgoing, &t.to, &current)))
            .or_else(|| cands.iter().find(|t| !has_reverse_transition(diagram, t)))
            .or_else(|| {
                cands.iter().find(|t| {
                    let fp = by_id.get(&current).and_then(|s| s.parent_id.clone());
                    let tp = by_id.get(&t.to).and_then(|s| s.parent_id.clone());
                    fp.is_some() && tp.is_some() && fp != tp
                })
            })
            .or_else(|| {
                if cands.len() == 1 {
                    cands.first()
                } else {
                    None
                }
            });
        let Some(next) = next else { break };
        path.push(next.to.clone());
        visited.insert(next.to.clone());
        current = next.to.clone();
    }
    path
}

fn state_size(state: &StateDiagramState) -> StateSize {
    if state.kind != StateKind::State {
        return StateSize {
            width: 1,
            height: 1,
            lines: vec![state.label.clone()],
        };
    }
    let m = measure_diagram_text_box(&state.label, 2, 1, None);
    StateSize {
        width: m.width,
        height: m.height,
        lines: m.lines,
    }
}
fn note_lines(note: &StateNote) -> Vec<String> {
    let lines: Vec<String> = note
        .lines
        .iter()
        .flat_map(|l| split_diagram_lines(l))
        .map(|l| l.trim().to_string())
        .collect();
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}
fn note_size(note: &StateNote) -> StateSize {
    let lines = note_lines(note);
    let inner = lines
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0)
        .max(1);
    StateSize {
        width: inner + 4,
        height: lines.len() as i32 + 2,
        lines,
    }
}
fn empty_layout(
    bounds: indexmap::IndexMap<String, StateDiagramBoxBounds>,
    sizes: indexmap::IndexMap<String, StateSize>,
) -> StateDiagramLayout {
    StateDiagramLayout {
        bounds,
        sizes,
        composite_bounds: indexmap::IndexMap::new(),
        note_bounds: vec![],
    }
}
fn shift_bounds(bounds: &mut [StateDiagramBoxBounds], dx: i32, dy: i32) {
    for b in bounds.iter_mut() {
        b.translate(dx, dy);
    }
}
fn all_layout_bounds(layout: &StateDiagramLayout) -> Vec<StateDiagramBoxBounds> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for b in layout
        .bounds
        .values()
        .chain(layout.composite_bounds.values())
    {
        if seen.insert(format!("{}@{}:{}:{}", b.id, b.left, b.top, b.width)) {
            out.push(b.clone());
        }
    }
    out
}
pub fn translate_state_diagram_layout(layout: &mut StateDiagramLayout, dx: i32, dy: i32) {
    let ids: Vec<String> = {
        let mut seen = HashSet::new();
        let mut v = Vec::new();
        for b in layout
            .bounds
            .values()
            .chain(layout.composite_bounds.values())
        {
            if seen.insert(b.id.clone()) {
                v.push(b.id.clone());
            }
        }
        v
    };
    for id in &ids {
        if let Some(b) = layout.bounds.get_mut(id) {
            b.translate(dx, dy);
        }
        if let Some(b) = layout.composite_bounds.get_mut(id) {
            b.translate(dx, dy);
        }
    }
    for nb in layout.note_bounds.iter_mut() {
        nb.translate(dx, dy);
    }
}
fn normalize_layout(layout: &mut StateDiagramLayout) {
    let all = all_layout_bounds(layout);
    if all.is_empty() {
        return;
    }
    let mut min_x = 0.min(all.iter().map(|b| b.left).min().unwrap_or(0));
    let mut min_y = 0.min(all.iter().map(|b| b.top).min().unwrap_or(0));
    for nb in &layout.note_bounds {
        min_x = min_x.min(nb.left);
        min_y = min_y.min(nb.top);
        if let Some(c) = &nb.connector {
            for p in &c.points {
                min_x = min_x.min(p.x);
                min_y = min_y.min(p.y);
            }
        }
    }
    if min_x == 0 && min_y == 0 {
        return;
    }
    translate_state_diagram_layout(layout, -min_x, -min_y);
}

fn add_composite_bounds(diagram: &StateDiagram, layout: &mut StateDiagramLayout) {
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
        diagram: &StateDiagram,
    ) {
        if layout.composite_bounds.contains_key(&comp.id) {
            return;
        }
        for child in comps_by_parent.get(&comp.id).cloned().unwrap_or_default() {
            add(layout, &child, states_by_parent, comps_by_parent, diagram);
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
        let left = child_bounds.iter().map(|b| b.left).min().unwrap() - 2;
        let top = child_bounds.iter().map(|b| b.top).min().unwrap() - 2;
        let right = child_bounds.iter().map(|b| b.left + b.width).max().unwrap() + 2;
        let bottom = child_bounds.iter().map(|b| b.top + b.height).max().unwrap() + 2;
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

fn intersects(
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
fn create_note_bound(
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

fn belongs_to_composite(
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

fn enforce_composite_margins(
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
        bound.left = bound
            .left
            .min(children.iter().map(|c| c.left - 2).min().unwrap());
        bound.top = bound
            .top
            .min(children.iter().map(|c| c.top - 2).min().unwrap());
        let right = (bound.left + bound.width)
            .max(children.iter().map(|c| c.left + c.width + 2).max().unwrap());
        let bottom = (bound.top + bound.height)
            .max(children.iter().map(|c| c.top + c.height + 2).max().unwrap());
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

fn expand_composite_for_internal_routing(diagram: &StateDiagram, layout: &mut StateDiagramLayout) {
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
            if belongs_to_composite(&s.id, &composite.id, &states_by_id, &comps_by_id) {
                if let Some(b) = layout.bounds.get(&s.id) {
                    rights.push(b.left + b.width);
                }
            }
        }
        for c in &diagram.composites {
            if c.parent_id.as_deref() == Some(composite.id.as_str()) {
                if let Some(b) = layout.composite_bounds.get(&c.id) {
                    rights.push(b.left + b.width);
                }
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

fn expand_composite_for_notes(diagram: &StateDiagram, layout: &mut StateDiagramLayout) {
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

fn find_note_connector(
    search: &StateSearchSpace,
    bounds: &StateDiagramNoteBounds,
    target: &StateDiagramBoxBounds,
    budget: &mut StateSearchBudget,
) -> Option<super::note::StateDiagramNoteConnector> {
    let connector_y = (bounds.top + 1).max(target.center_y.min(bounds.top + bounds.height - 2));
    let right = bounds.note.position == NotePositionSide::Right;
    let end = DiagramPoint {
        x: if right {
            bounds.left - 1
        } else {
            bounds.left + bounds.width
        },
        y: connector_y,
    };
    let goal = DiagramPoint {
        x: end.x + if right { -1 } else { 1 },
        y: end.y,
    };
    let target_x = if right {
        target.left + target.width
    } else {
        target.left - 1
    };
    let mut starts: Vec<DiagramPoint> = vec![
        DiagramPoint {
            x: target_x,
            y: target.center_y,
        },
        DiagramPoint {
            x: target_x,
            y: target.top - 1,
        },
        DiagramPoint {
            x: target_x,
            y: target.top + target.height,
        },
    ];
    for off in 0..target.height {
        starts.push(DiagramPoint {
            x: target.left - 1,
            y: target.top + off,
        });
    }
    for off in 0..target.height {
        starts.push(DiagramPoint {
            x: target.left + target.width,
            y: target.top + off,
        });
    }
    for off in 0..target.width {
        starts.push(DiagramPoint {
            x: target.left + off,
            y: target.top - 1,
        });
    }
    for off in 0..target.width {
        starts.push(DiagramPoint {
            x: target.left + off,
            y: target.top + target.height,
        });
    }
    let is_free = |p: DiagramPoint| -> bool {
        p.x >= 0
            && !search.blocked.contains(&format!("{}:{}", p.x, p.y))
            && !(p.x >= bounds.left
                && p.x < bounds.left + bounds.width
                && p.y >= bounds.top
                && p.y < bounds.top + bounds.height)
    };
    if !is_free(end) || !is_free(goal) {
        return None;
    }
    for start in starts.iter().filter(|s| is_free(**s)) {
        let direct1 = vec![
            *start,
            DiagramPoint {
                x: start.x,
                y: goal.y,
            },
            goal,
            end,
        ];
        let direct2 = vec![
            *start,
            DiagramPoint {
                x: goal.x,
                y: start.y,
            },
            goal,
            end,
        ];
        for direct in [direct1, direct2] {
            if orthogonal_path_points(&direct).iter().all(|p| is_free(*p)) {
                return Some(super::note::StateDiagramNoteConnector {
                    connector_y,
                    points: direct,
                });
            }
        }
    }
    let margin = 8;
    let expanded = StateSearchSpace {
        blocked: search.blocked.clone(),
        min_x: 0,
        min_y: target.top.min(bounds.top).min(search.min_y) - margin,
        max_x: (target.left + target.width)
            .max(bounds.left + bounds.width)
            .max(search.max_x)
            + margin,
        max_y: (target.top + target.height)
            .max(bounds.top + bounds.height)
            .max(search.max_y)
            + margin,
    };
    let path = find_state_manhattan_path(&starts, goal, &expanded, &expanded, budget, is_free)?;
    let mut pts = path;
    pts.push(end);
    Some(super::note::StateDiagramNoteConnector {
        connector_y,
        points: pts,
    })
}

fn rect_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    b: &StateDiagramBoxBounds,
) -> crate::merman::core::spatial::SpatialClaim {
    spatial_rect_claim(id, owner, role, &b.rect()).unwrap_or(
        crate::merman::core::spatial::SpatialClaim {
            id: id.into(),
            owner: owner.into(),
            role,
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

fn outside_note_placement(
    space: &SpatialIndex,
    note: &StateNote,
    index: usize,
    target: &StateDiagramBoxBounds,
    size: &StateSize,
) -> Result<
    (
        StateDiagramNoteBounds,
        super::note::StateDiagramNoteConnector,
    ),
    String,
> {
    let search = create_state_search_space(space, |_| 0);
    let top = search.max_y + 4;
    let owner = format!("note:{index}:outside");
    let positions = [
        note.position,
        if note.position == NotePositionSide::Left {
            NotePositionSide::Right
        } else {
            NotePositionSide::Left
        },
    ];
    let free =
        |space: &SpatialIndex, bound: &StateDiagramNoteBounds, pts: &[DiagramPoint]| -> bool {
            let body = spatial_rect_claim(
                &format!("{owner}:body"),
                &owner,
                SpatialRole::Body,
                &bound.rect(),
            );
            let conn = spatial_path_claim(
                &format!("{owner}:connector"),
                &owner,
                SpatialRole::Boundary,
                pts,
            );
            let (Ok(body), Ok(conn)) = (body, conn) else {
                return false;
            };
            let pol = crate::merman::core::spatial::SpatialCollisionPolicy {
                clearance: crate::merman::core::spatial::SpatialClearancePolicy::uniform(1),
                ..Default::default()
            };
            space.is_free(&body, &pol).unwrap_or(false)
                && space.is_free(&conn, &Default::default()).unwrap_or(false)
        };
    for position in positions {
        let mut aligned_note = note.clone();
        aligned_note.position = position;
        let aligned = create_note_bound(
            &aligned_note,
            index,
            if position == NotePositionSide::Left {
                search.min_x - size.width - 4
            } else {
                search.max_x + 4
            },
            target.center_y - size.height / 2,
            size,
        );
        let aligned_note_x = if position == NotePositionSide::Left {
            aligned.left + aligned.width
        } else {
            aligned.left - 1
        };
        let aligned_cy =
            (aligned.top + 1).max(target.center_y.min(aligned.top + aligned.height - 2));
        let aligned_tx = if position == NotePositionSide::Left {
            target.left - 1
        } else {
            target.left + target.width
        };
        let aligned_conn = super::note::StateDiagramNoteConnector {
            connector_y: aligned_cy,
            points: vec![
                DiagramPoint {
                    x: aligned_tx,
                    y: target.center_y,
                },
                DiagramPoint {
                    x: aligned_note_x,
                    y: aligned_cy,
                },
            ],
        };
        if free(space, &aligned, &aligned_conn.points) {
            let mut b = aligned;
            b.connector = Some(aligned_conn.clone());
            return Ok((b, aligned_conn));
        }
        let rail_x = if position == NotePositionSide::Left {
            search.min_x - 2
        } else {
            search.max_x + 2
        };
        let mut bound_note = note.clone();
        bound_note.position = position;
        let bound = create_note_bound(
            &bound_note,
            index,
            if position == NotePositionSide::Left {
                rail_x - size.width - 2
            } else {
                rail_x + 3
            },
            top,
            size,
        );
        let note_x = if position == NotePositionSide::Left {
            bound.left + bound.width
        } else {
            bound.left - 1
        };
        let connector_y = bound.top + 1;
        let side_x = if position == NotePositionSide::Left {
            target.left - 1
        } else {
            target.left + target.width
        };
        let mut escapes: Vec<Vec<DiagramPoint>> = Vec::new();
        for y in [target.top, target.center_y, target.top + target.height - 1] {
            escapes.push(vec![
                DiagramPoint { x: side_x, y },
                DiagramPoint { x: rail_x, y },
            ]);
        }
        escapes.push(vec![
            DiagramPoint {
                x: target.center_x,
                y: target.top - 1,
            },
            DiagramPoint {
                x: rail_x,
                y: target.top - 1,
            },
        ]);
        // fix: second escape uses centerX on first leg in upstream (see below replacement)
        escapes.push(vec![
            DiagramPoint {
                x: target.center_x,
                y: target.top + target.height,
            },
            DiagramPoint {
                x: rail_x,
                y: target.top + target.height,
            },
        ]);
        for escape in escapes {
            let mut pts = escape;
            pts.push(DiagramPoint {
                x: rail_x,
                y: connector_y,
            });
            pts.push(DiagramPoint {
                x: note_x,
                y: connector_y,
            });
            let conn = super::note::StateDiagramNoteConnector {
                connector_y,
                points: pts.clone(),
            };
            if free(space, &bound, &pts) {
                let mut b = bound.clone();
                b.connector = Some(conn.clone());
                return Ok((b, conn));
            }
        }
    }
    for vertical_below in [true, false] {
        let rail_y = if vertical_below {
            search.max_y + 2
        } else {
            search.min_y - 2
        };
        let bound = create_note_bound(
            note,
            index,
            if note.position == NotePositionSide::Left {
                search.min_x - size.width - 4
            } else {
                search.max_x + 4
            },
            if vertical_below {
                rail_y + 2
            } else {
                rail_y - size.height - 2
            },
            size,
        );
        let note_x = if note.position == NotePositionSide::Left {
            bound.left + bound.width
        } else {
            bound.left - 1
        };
        let connector_y = bound.top + 1;
        let target_y = if vertical_below {
            target.top + target.height
        } else {
            target.top - 1
        };
        let mut escapes: Vec<Vec<DiagramPoint>> = Vec::new();
        for x in [target.left, target.center_x, target.left + target.width - 1] {
            escapes.push(vec![
                DiagramPoint { x, y: target_y },
                DiagramPoint { x, y: rail_y },
            ]);
        }
        escapes.push(vec![
            DiagramPoint {
                x: target.left,
                y: target_y,
            },
            DiagramPoint {
                x: target.left - 1,
                y: target_y,
            },
            DiagramPoint {
                x: target.left - 1,
                y: rail_y,
            },
        ]);
        escapes.push(vec![
            DiagramPoint {
                x: target.left + target.width - 1,
                y: target_y,
            },
            DiagramPoint {
                x: target.left + target.width,
                y: target_y,
            },
            DiagramPoint {
                x: target.left + target.width,
                y: rail_y,
            },
        ]);
        for escape in escapes {
            let mut pts = escape;
            pts.push(DiagramPoint {
                x: note_x,
                y: connector_y,
            });
            let conn = super::note::StateDiagramNoteConnector {
                connector_y,
                points: pts.clone(),
            };
            if free(space, &bound, &pts) {
                let mut b = bound.clone();
                b.connector = Some(conn.clone());
                return Ok((b, conn));
            }
        }
    }
    Err(format!(
        "State {} has no exterior note corridor",
        note.target
    ))
}

fn place_notes(
    diagram: &StateDiagram,
    layout: &mut StateDiagramLayout,
    plans: &[RenderPlan],
    budget: &mut StateSearchBudget,
) -> Result<(), String> {
    if diagram.notes.is_empty() {
        return Ok(());
    }
    let composite_ids: HashSet<String> = diagram.composites.iter().map(|c| c.id.clone()).collect();
    let mut note_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for b in layout.bounds.values() {
        if composite_ids.contains(&b.id) {
            continue;
        }
        note_claims.push(rect_claim(
            &format!("state:{}", b.id),
            &format!("state:{}", b.id),
            SpatialRole::Body,
            b,
        ));
    }
    let mut note_space = SpatialIndex::empty().add(&note_claims).map_err(|e| e)?;
    let mut reserved_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        let src: Vec<DiagramPoint> = plan.path.iter().take(2).cloned().collect();
        let tgt: Vec<DiagramPoint> = plan
            .path
            .iter()
            .skip(plan.path.len().saturating_sub(2))
            .cloned()
            .collect();
        reserved_claims.push(path_claim(
            &format!("transition-terminal:{i}:source"),
            &format!("transition-terminal:{i}:source"),
            SpatialRole::Route,
            &src,
        ));
        reserved_claims.push(path_claim(
            &format!("transition-terminal:{i}:target"),
            &format!("transition-terminal:{i}:target"),
            SpatialRole::Route,
            &tgt,
        ));
    }
    let mut reserved = note_space.add(&reserved_claims).map_err(|e| e)?;
    let mut space_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        space_claims.push(path_claim(
            &format!("transition:{i}"),
            &format!("transition:{i}"),
            SpatialRole::Route,
            &plan.path,
        ));
        if let Some(l) = &plan.label {
            let w = l
                .lines
                .iter()
                .map(|x| diagram_text_width(x))
                .max()
                .unwrap_or(0);
            let bb = StateDiagramBoxBounds::new(
                &format!("transition-label:{i}"),
                l.x,
                l.y,
                w,
                l.lines.len() as i32,
            );
            space_claims.push(rect_claim(
                &format!("transition-label:{i}"),
                &format!("transition-label:{i}"),
                SpatialRole::Label,
                &bb,
            ));
        }
    }
    let mut space = reserved.add(&space_claims).map_err(|e| e)?;
    let mut placed: Vec<StateDiagramNoteBounds> = Vec::new();
    for (index, note) in diagram.notes.iter().enumerate() {
        let Some(target) = layout.bounds.get(&note.target).cloned() else {
            continue;
        };
        let size = note_size(note);
        let gap = 4;
        let base_left = if note.position == NotePositionSide::Right {
            target.left + target.width + gap
        } else {
            target.left - size.width - gap
        };
        let base_top = target.center_y - size.height / 2;
        let mut candidates_tops: Vec<i32> = vec![
            base_top,
            target.top - size.height - 2,
            target.top + target.height + 2,
        ];
        for d in 0..12 {
            candidates_tops.push(base_top - d - 1);
            candidates_tops.push(base_top + d + 1);
        }
        let mut candidate_bounds: Vec<StateDiagramNoteBounds> = Vec::new();
        for outward in 0..5 {
            for top in &candidates_tops {
                candidate_bounds.push(create_note_bound(
                    note,
                    index,
                    base_left
                        + if note.position == NotePositionSide::Right {
                            1
                        } else {
                            -1
                        } * outward
                            * (size.width + 2),
                    *top,
                    &size,
                ));
            }
        }
        let find_placement = |candidate_space: &SpatialIndex,
                              limit: usize,
                              budget: &mut StateSearchBudget|
         -> Option<(
            StateDiagramNoteBounds,
            super::note::StateDiagramNoteConnector,
        )> {
            let connector_search = create_state_search_space(candidate_space, |role| {
                if role == SpatialRole::Label { 1 } else { 0 }
            });
            for bound in candidate_bounds.iter().take(limit) {
                if bound.left < 0 {
                    continue;
                }
                let owner = format!("note:{index}");
                let claim = rect_claim(
                    &format!("{owner}:body"),
                    &owner,
                    SpatialRole::Body,
                    &StateDiagramBoxBounds {
                        id: bound.id.clone(),
                        left: bound.left,
                        top: bound.top,
                        width: bound.width,
                        height: bound.height,
                        center_x: bound.center_x,
                        center_y: bound.center_y,
                    },
                );
                let pol = crate::merman::core::spatial::SpatialCollisionPolicy {
                    clearance: crate::merman::core::spatial::SpatialClearancePolicy::uniform(1),
                    ..Default::default()
                };
                if !candidate_space.is_free(&claim, &pol).unwrap_or(false) {
                    continue;
                }
                if let Some(conn) = find_note_connector(&connector_search, bound, &target, budget) {
                    let mut b = bound.clone();
                    b.connector = Some(conn.clone());
                    return Some((b, conn));
                }
            }
            None
        };
        let placement = find_placement(&space, 1, budget)
            .or_else(|| find_placement(&note_space, 1, budget))
            .or_else(|| find_placement(&space, MAX_STRICT_NOTE_PLACEMENTS, budget))
            .or_else(|| find_placement(&reserved, candidate_bounds.len(), budget))
            .or_else(|| outside_note_placement(&note_space, note, index, &target, &size).ok());
        let Some((bound, conn)) = placement else {
            return Err(format!(
                "State {} has no exterior note corridor",
                note.target
            ));
        };
        let owner = format!("note:{index}");
        let claims = [
            rect_claim(
                &format!("{owner}:body"),
                &owner,
                SpatialRole::Body,
                &StateDiagramBoxBounds {
                    id: bound.id.clone(),
                    left: bound.left,
                    top: bound.top,
                    width: bound.width,
                    height: bound.height,
                    center_x: bound.center_x,
                    center_y: bound.center_y,
                },
            ),
            path_claim(
                &format!("{owner}:connector"),
                &owner,
                SpatialRole::Boundary,
                &conn.points,
            ),
        ];
        placed.push(bound);
        note_space = note_space.add(&claims).map_err(|e| e)?;
        reserved = reserved.add(&claims).map_err(|e| e)?;
        space = space.add(&claims).map_err(|e| e)?;
    }
    layout.note_bounds = placed;
    Ok(())
}

fn finalize_layout(
    diagram: &StateDiagram,
    layout: &mut StateDiagramLayout,
    budget: &mut StateSearchBudget,
) -> Result<(), String> {
    if diagram.composites.is_empty() && diagram.notes.is_empty() {
        return Ok(());
    }
    add_composite_bounds(diagram, layout);
    normalize_layout(layout);
    expand_composite_for_internal_routing(diagram, layout);
    if !diagram.notes.is_empty() {
        let all_bottom = layout
            .bounds
            .values()
            .map(|b| b.top + b.height)
            .max()
            .unwrap_or(0)
            .max(0);
        let all_top = layout
            .bounds
            .values()
            .map(|b| b.top)
            .min()
            .unwrap_or(0)
            .min(0);
        let plans = super::routing::create_state_transition_render_plans(
            &super::visible_model::prepare_visible_state_diagram(diagram),
            &layout.bounds,
            all_bottom + 3,
            Some(all_top - 3),
            &[],
            false,
            budget,
        )?;
        place_notes(diagram, layout, &plans, budget)?;
    }
    expand_composite_for_notes(diagram, layout);
    expand_composite_for_internal_routing(diagram, layout);
    let _ = separate_external_bounds_from_composites(diagram, layout);
    normalize_layout(layout);
    Ok(())
}

pub fn create_state_diagram_layout(
    diagram: &StateDiagram,
    options: &StateDiagramLayoutOptions,
) -> Result<StateDiagramLayout, String> {
    let mut budget = options
        .search_budget
        .unwrap_or_else(create_state_search_budget);
    if matches!(diagram.direction, StateDirection::Lr | StateDirection::Rl) {
        let mut layout = create_horizontal_layout(diagram, options);
        finalize_layout(diagram, &mut layout, &mut budget)?;
        return Ok(layout);
    }
    let ranks = compute_ranks(diagram);
    let max_rank = ranks.values().copied().max().unwrap_or(0).max(0);
    let mut by_rank: indexmap::IndexMap<i32, Vec<StateDiagramState>> = indexmap::IndexMap::new();
    for s in &diagram.states {
        let rank = if diagram.direction == StateDirection::Bt {
            max_rank - ranks.get(&s.id).copied().unwrap_or(0)
        } else {
            ranks.get(&s.id).copied().unwrap_or(0)
        };
        by_rank.entry(rank).or_default().push(s.clone());
    }
    let mut rank_keys: Vec<i32> = by_rank.keys().copied().collect();
    rank_keys.sort();
    let sizes: indexmap::IndexMap<String, StateSize> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), state_size(s)))
        .collect();
    let mut bounds: indexmap::IndexMap<String, StateDiagramBoxBounds> = indexmap::IndexMap::new();
    let mut outgoing_rows: HashMap<String, i32> = HashMap::new();
    let mut self_counts: HashMap<String, i32> = HashMap::new();
    for t in &diagram.transitions {
        let rows = measure_state_transition_label(&t.label).2;
        let e = outgoing_rows.entry(t.from.clone()).or_insert(0);
        *e = (*e).max(rows);
        if t.from == t.to {
            *self_counts.entry(t.from.clone()).or_insert(0) += 1;
        }
    }
    let single_center = rank_keys
        .iter()
        .filter_map(|k| {
            let states = by_rank.get(k)?;
            if states.len() == 1 {
                Some(sizes[&states[0].id].width / 2)
            } else {
                None
            }
        })
        .max()
        .unwrap_or(0)
        .max(0);
    let mut y = 0i32;
    for rank in &rank_keys {
        let states = by_rank.get(rank).unwrap().clone();
        let row_h = states
            .iter()
            .map(|s| sizes[&s.id].height)
            .max()
            .unwrap_or(0);
        let mut x = 0i32;
        for s in &states {
            let sz = sizes.get(&s.id).unwrap().clone();
            let top = y + (row_h - sz.height) / 2;
            let left = if states.len() == 1 {
                single_center - sz.width / 2
            } else {
                x
            };
            bounds.insert(
                s.id.clone(),
                StateDiagramBoxBounds::new(&s.id, left, top, sz.width, sz.height),
            );
            x += sz.width + options.min_state_gap + 8;
        }
        let label_rows = states
            .iter()
            .map(|s| outgoing_rows.get(&s.id).copied().unwrap_or(0))
            .max()
            .unwrap_or(0);
        let self_rows = states
            .iter()
            .map(|s| self_counts.get(&s.id).copied().unwrap_or(0) * 3 + 1)
            .max()
            .unwrap_or(0);
        let pseudo_clearance = if states.iter().any(|s| s.kind == StateKind::Choice) {
            2
        } else {
            0
        };
        y += row_h + 4.max(label_rows + 3).max(self_rows) + pseudo_clearance;
    }
    let mut layout = empty_layout(bounds, sizes);
    finalize_layout(diagram, &mut layout, &mut budget)?;
    Ok(layout)
}

fn create_horizontal_layout(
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
        let size = sizes.get(&state.id).unwrap().clone();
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
        let left = bound
            .left
            .min(occupied.iter().map(|p| p.x).min().unwrap() - 1);
        let top = bound
            .top
            .min(occupied.iter().map(|p| p.y).min().unwrap() - 1);
        let right = (bound.left + bound.width).max(occupied.iter().map(|p| p.x).max().unwrap() + 2);
        let bottom =
            (bound.top + bound.height).max(occupied.iter().map(|p| p.y).max().unwrap() + 2);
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
