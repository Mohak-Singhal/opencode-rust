//! Separation of top-level items (nodes and subgraphs) and subgraph layout.

use super::bounds::{
    choose_subgraph_label_side, node_bounds_translate, subgraph_bound_from_children,
    subgraph_route_bounds,
};
use super::ranks::{is_horizontal_direction, visual_length};
use super::{MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP, MIN_SUBGRAPH_VERTICAL_EDGE_GAP, OrderedMap};
use crate::merman::core::geometry::DiagramBounds;
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::flowchart::labels::{
    flowchart_horizontal_label_rank_gap, flowchart_label_width,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute, FlowchartNodeBounds,
    FlowchartSubgraph, FlowchartSubgraphBounds,
};
use std::collections::{HashMap, HashSet};

mod passes;
use passes::{
    collect_top_items, rank_top_items, resolve_wrapped_overlaps, separate_local_items,
    separate_ranks_across, separate_ranks_along,
};

#[derive(Clone, Debug)]
struct TopItem {
    id: String,
    node_ids: Vec<String>,
    rank: i32,
}

fn top_bounds(
    item: &TopItem,
    nb: &OrderedMap<String, FlowchartNodeBounds>,
    sb: &OrderedMap<String, FlowchartSubgraphBounds>,
) -> DiagramBounds {
    if let Some(b) = sb.get(&item.id) {
        b.rect()
    } else {
        nb.get(&item.id).map(|b| b.rect()).unwrap_or_default()
    }
}
fn top_level_of(sg_by_id: &HashMap<String, FlowchartSubgraph>, id: &str) -> String {
    let mut cur = sg_by_id.get(id);
    while let Some(s) = cur
        && let Some(p) = &s.parent_id
    {
        cur = sg_by_id.get(p);
    }
    cur.map(|s| s.id.clone()).unwrap_or_else(|| id.to_string())
}
// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
fn move_top_item(
    item: &TopItem,
    dx: i32,
    dy: i32,
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
    top_ids: &HashSet<String>,
    sgs: &[FlowchartSubgraph],
    sg_by_id: &HashMap<String, FlowchartSubgraph>,
) {
    for nid in &item.node_ids {
        if let Some(b) = nb.get_mut(nid) {
            node_bounds_translate(b, dx, dy);
        }
    }
    if !top_ids.contains(&item.id) {
        return;
    }
    for sg in sgs {
        if top_level_of(sg_by_id, &sg.id) != item.id {
            continue;
        }
        if let Some(b) = sb.get_mut(&sg.id) {
            b.translate(dx, dy);
        }
    }
}
fn min_sg_edge_gap(
    diagram: &FlowchartDiagram,
    from_id: &str,
    to_id: &str,
    by_ep: &HashMap<String, String>,
    gap: i32,
    horizontal: bool,
) -> i32 {
    let node_ids = diagram.node_ids();
    let matching: Vec<&FlowchartEdge> = diagram
        .edges
        .iter()
        .filter(|e| {
            !e.order_only
                && (!node_ids.contains(&e.from) || !node_ids.contains(&e.to))
                && by_ep.get(&e.from).map(|s| s.as_str()) == Some(from_id)
                && by_ep.get(&e.to).map(|s| s.as_str()) == Some(to_id)
        })
        .collect();
    if matching.is_empty() {
        return gap;
    }
    let mut r = gap.max(if horizontal {
        MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP
    } else {
        MIN_SUBGRAPH_VERTICAL_EDGE_GAP
    });
    for e in matching {
        if e.label.is_empty() {
            continue;
        }
        let req = if horizontal {
            flowchart_horizontal_label_rank_gap(flowchart_label_width(&e.label, visual_length))
        } else {
            split_diagram_lines(&e.label).len() as i32 + 2
        };
        r = r.max(req);
    }
    r
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
fn ensure_sg_clearance(
    diagram: &FlowchartDiagram,
    items: &[TopItem],
    by_ep: &HashMap<String, String>,
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
    gap: i32,
    horizontal: bool,
    reversed: bool,
    top_ids: &HashSet<String>,
    sgs: &[FlowchartSubgraph],
    sg_by_id: &HashMap<String, FlowchartSubgraph>,
) -> bool {
    let node_ids = diagram.node_ids();
    let pstart = |b: &DiagramBounds| {
        let s = if horizontal { b.left } else { b.top };
        let z = if horizontal { b.width } else { b.height };
        if reversed { -(s + z) } else { s }
    };
    let pend = |b: &DiagramBounds| pstart(b) + (if horizontal { b.width } else { b.height });
    let ep_rect = |id: &str,
                   nb: &OrderedMap<String, FlowchartNodeBounds>,
                   sb: &OrderedMap<String, FlowchartSubgraphBounds>|
     -> Option<DiagramBounds> {
        nb.get(id)
            .map(|b| b.rect())
            .or_else(|| sb.get(id).map(|b| b.rect()))
    };
    let mut adjusted = false;
    let item_idx: HashMap<String, usize> = items
        .iter()
        .enumerate()
        .map(|(i, it)| (it.id.clone(), i))
        .collect();
    for e in &diagram.edges {
        if e.order_only || (node_ids.contains(&e.from) && node_ids.contains(&e.to)) {
            continue;
        }
        let fi = by_ep.get(&e.from).cloned().unwrap_or_default();
        let ti = by_ep.get(&e.to).cloned().unwrap_or_default();
        let (Some(&fidx), Some(&tidx)) = (item_idx.get(&fi), item_idx.get(&ti)) else {
            continue;
        };
        if fidx == tidx {
            continue;
        }
        let (Some(fb), Some(tb)) = (ep_rect(&e.from, nb, sb), ep_rect(&e.to, nb, sb)) else {
            continue;
        };
        if pstart(&tb) <= pstart(&fb) {
            continue;
        }
        let req = min_sg_edge_gap(
            diagram,
            &items[fidx].id,
            &items[tidx].id,
            by_ep,
            gap,
            horizontal,
        );
        let deficit = pend(&fb) + req - pstart(&tb);
        if deficit <= 0 {
            continue;
        }
        adjusted = true;
        let to_start = pstart(&top_bounds(&items[tidx], nb, sb));
        let offset = if reversed { -deficit } else { deficit };
        for (ci, item) in items.iter().enumerate() {
            if ci != tidx && pstart(&top_bounds(item, nb, sb)) < to_start {
                continue;
            }
            if ci == fidx {
                continue;
            }
            let it = item.clone();
            move_top_item(
                &it,
                if horizontal { offset } else { 0 },
                if horizontal { 0 } else { offset },
                nb,
                sb,
                top_ids,
                sgs,
                sg_by_id,
            );
        }
    }
    adjusted
}

/// Shared, read-only state of one `separate_top_level_items` pass.
struct Sep<'d> {
    diagram: &'d FlowchartDiagram,
    gap: i32,
    horizontal: bool,
    reversed: bool,
    by_ep: HashMap<String, String>,
    top_ids: HashSet<String>,
    sgs: Vec<FlowchartSubgraph>,
    sg_by_id: HashMap<String, FlowchartSubgraph>,
}

impl Sep<'_> {
    /// Start of `b` along the primary axis (negated for reversed directions).
    fn pstart(&self, b: &DiagramBounds) -> i32 {
        let s = if self.horizontal { b.left } else { b.top };
        let z = if self.horizontal { b.width } else { b.height };
        if self.reversed { -(s + z) } else { s }
    }
    fn pend(&self, b: &DiagramBounds) -> i32 {
        self.pstart(b) + (if self.horizontal { b.width } else { b.height })
    }
    fn edge_gap(&self, from_id: &str, to_id: &str) -> i32 {
        min_sg_edge_gap(
            self.diagram,
            from_id,
            to_id,
            &self.by_ep,
            self.gap,
            self.horizontal,
        )
    }
    fn move_item(
        &self,
        item: &TopItem,
        dx: i32,
        dy: i32,
        nb: &mut OrderedMap<String, FlowchartNodeBounds>,
        sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
    ) {
        move_top_item(
            item,
            dx,
            dy,
            nb,
            sb,
            &self.top_ids,
            &self.sgs,
            &self.sg_by_id,
        );
    }
    fn ensure_clearance(
        &self,
        items: &[TopItem],
        nb: &mut OrderedMap<String, FlowchartNodeBounds>,
        sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
    ) -> bool {
        ensure_sg_clearance(
            self.diagram,
            items,
            &self.by_ep,
            nb,
            sb,
            self.gap,
            self.horizontal,
            self.reversed,
            &self.top_ids,
            &self.sgs,
            &self.sg_by_id,
        )
    }
}

pub(super) fn separate_top_level_items(
    diagram: &FlowchartDiagram,
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
    gap: i32,
    target_width: Option<i32>,
) -> bool {
    let has_local = diagram
        .subgraphs
        .iter()
        .any(|s| s.direction.is_some_and(|d| d != diagram.direction));
    let sgs = diagram.subgraphs.clone();
    let sg_by_id: HashMap<String, FlowchartSubgraph> =
        sgs.iter().map(|s| (s.id.clone(), s.clone())).collect();
    let top_ids: HashSet<String> = sgs
        .iter()
        .filter(|s| s.parent_id.is_none())
        .map(|s| s.id.clone())
        .collect();
    let (mut items, by_ep) = collect_top_items(diagram, nb, sb, &sgs, &sg_by_id);
    if items.len() < 2 {
        return false;
    }
    let sep = Sep {
        diagram,
        gap,
        horizontal: is_horizontal_direction(diagram.direction),
        reversed: diagram.direction == FlowchartDirection::Rl
            || diagram.direction == FlowchartDirection::Bt,
        by_ep,
        top_ids,
        sgs,
        sg_by_id,
    };
    if has_local {
        return separate_local_items(&sep, &mut items, nb, sb);
    }
    let ranked_idx: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| sep.top_ids.contains(&it.id))
        .map(|(i, _)| i)
        .collect();
    if ranked_idx.len() < 2 {
        return sep.ensure_clearance(&items, nb, sb);
    }
    let by_rank = rank_top_items(&sep, &mut items, &ranked_idx);
    let mut rkeys: Vec<i32> = by_rank.keys().copied().collect();
    rkeys.sort();
    let mut moved = separate_ranks_along(&sep, &items, &by_rank, &rkeys, nb, sb);
    moved |= separate_ranks_across(&sep, &items, &by_rank, &rkeys, nb, sb);
    if target_width.is_some() && !sep.horizontal {
        moved |= resolve_wrapped_overlaps(&sep, &items, nb, sb);
    }
    moved = sep.ensure_clearance(&items, nb, sb) || moved;
    moved
}

pub(super) fn layout_subgraphs(
    diagram: &FlowchartDiagram,
    nb: &OrderedMap<String, FlowchartNodeBounds>,
    routes: &[FlowchartEdgeRoute],
) -> OrderedMap<String, FlowchartSubgraphBounds> {
    let mut out: OrderedMap<String, FlowchartSubgraphBounds> = OrderedMap::default();
    let node_ids = diagram.node_ids();
    for sg in diagram.subgraphs.iter().rev() {
        let mut children: Vec<DiagramBounds> = Vec::new();
        for nid in &sg.node_ids {
            if let Some(b) = nb.get(nid) {
                children.push(b.rect());
            }
        }
        let direct: HashSet<String> = sg.node_ids.iter().cloned().collect();
        children.extend(subgraph_route_bounds(&direct, routes));
        for child in &diagram.subgraphs {
            if child.parent_id.as_deref() != Some(sg.id.as_str()) {
                continue;
            }
            if let Some(b) = out.get(&child.id) {
                children.push(b.rect());
            }
        }
        if !children.is_empty() {
            let mut b = subgraph_bound_from_children(&sg.id, &sg.label, &children);
            b.label_side = choose_subgraph_label_side(&b, routes, &node_ids);
            out.insert(sg.id.clone(), b);
        }
    }
    out
}
