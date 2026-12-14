//! Port of upstream `state/layout.ts`.
use super::routing::{
    RenderPlan, has_reverse_transition, is_state_horizontal_feedback,
    measure_state_transition_label,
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

mod composites;
mod horizontal;
mod notes;
mod ranks;

pub use composites::separate_external_bounds_from_composites;
use composites::{
    add_composite_bounds, belongs_to_composite, create_note_bound, enforce_composite_margins,
    expand_composite_for_internal_routing, expand_composite_for_notes, intersects,
};
use horizontal::create_horizontal_layout;
pub use horizontal::{
    expand_composite_bounds_for_feedback, expand_composite_bounds_for_internal_transitions,
};
use notes::place_notes;
use ranks::{compute_main_path, compute_ranks, note_size, state_size};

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
