//! Separation of top-level items (nodes and subgraphs) and subgraph layout.

use super::bounds::{
    bounds_from_children, choose_subgraph_label_side, node_bounds_translate,
    subgraph_bound_from_children, subgraph_route_bounds,
};
use super::local::{collect_subgraph_node_ids, rank_graph_components};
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

#[allow(clippy::too_many_arguments)]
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
    let mut covered: HashSet<String> = HashSet::new();
    let mut items: Vec<TopItem> = Vec::new();
    let mut by_ep: HashMap<String, String> = HashMap::new();
    for sg in &sgs {
        if sg.parent_id.is_some() {
            continue;
        }
        if !sb.contains_key(&sg.id) {
            continue;
        }
        let nids = collect_subgraph_node_ids(diagram, &sg.id);
        if nids.is_empty() {
            continue;
        }
        items.push(TopItem {
            id: sg.id.clone(),
            node_ids: nids.clone(),
            rank: 0,
        });
        by_ep.insert(sg.id.clone(), sg.id.clone());
        for nid in &nids {
            covered.insert(nid.clone());
            by_ep.insert(nid.clone(), sg.id.clone());
        }
    }
    for sg in &sgs {
        let t = top_level_of(&sg_by_id, &sg.id);
        by_ep.insert(sg.id.clone(), t);
    }
    for n in &diagram.nodes {
        if covered.contains(&n.id) {
            continue;
        }
        if !nb.contains_key(&n.id) {
            continue;
        }
        items.push(TopItem {
            id: n.id.clone(),
            node_ids: vec![n.id.clone()],
            rank: 0,
        });
        by_ep.insert(n.id.clone(), n.id.clone());
    }
    if items.len() < 2 {
        return false;
    }
    let horizontal = is_horizontal_direction(diagram.direction);
    if has_local {
        let mut outgoing: OrderedMap<String, Vec<String>> = OrderedMap::default();
        for it in &items {
            outgoing.insert(it.id.clone(), vec![]);
        }
        for e in &diagram.edges {
            let (Some(f), Some(t)) = (by_ep.get(&e.from), by_ep.get(&e.to)) else {
                continue;
            };
            if f != t
                && let Some(v) = outgoing.get_mut(f)
                && !v.contains(t)
            {
                v.push(t.clone());
            }
        }
        let ranks = rank_graph_components(
            &items.iter().map(|i| i.id.clone()).collect::<Vec<_>>(),
            &outgoing,
        );
        items.sort_by(|a, b| {
            let (ra, rb) = (
                ranks.get(&a.id).copied().unwrap_or(0),
                ranks.get(&b.id).copied().unwrap_or(0),
            );
            let (ca, cb) = (
                if horizontal {
                    top_bounds(a, nb, sb).center_x
                } else {
                    top_bounds(a, nb, sb).center_y
                },
                if horizontal {
                    top_bounds(b, nb, sb).center_x
                } else {
                    top_bounds(b, nb, sb).center_y
                },
            );
            ra.cmp(&rb).then(ca.cmp(&cb))
        });
        let mut cursor: Option<i32> = None;
        let mut prev_id: Option<String> = None;
        let mut moved = false;
        for item in &items {
            let ib = top_bounds(item, nb, sb);
            let (start, size) = (
                if horizontal { ib.left } else { ib.top },
                if horizontal { ib.width } else { ib.height },
            );
            let Some(cur) = cursor else {
                cursor = Some(start + size);
                prev_id = Some(item.id.clone());
                continue;
            };
            let pair = prev_id
                .as_deref()
                .map(|p| {
                    min_sg_edge_gap(diagram, p, &item.id, &by_ep, gap, horizontal).max(
                        min_sg_edge_gap(diagram, &item.id, p, &by_ep, gap, horizontal),
                    )
                })
                .unwrap_or(gap);
            let shift = cur + pair - start;
            moved = moved || shift != 0;
            let it = item.clone();
            move_top_item(
                &it,
                if horizontal { shift } else { 0 },
                if horizontal { 0 } else { shift },
                nb,
                sb,
                &top_ids,
                &sgs,
                &sg_by_id,
            );
            cursor = Some(start + shift + size);
            prev_id = Some(item.id.clone());
        }
        return moved;
    }
    let ranked_idx: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| top_ids.contains(&it.id))
        .map(|(i, _)| i)
        .collect();
    let reversed =
        diagram.direction == FlowchartDirection::Rl || diagram.direction == FlowchartDirection::Bt;
    let pstart = |b: &DiagramBounds| {
        let s = if horizontal { b.left } else { b.top };
        let z = if horizontal { b.width } else { b.height };
        if reversed { -(s + z) } else { s }
    };
    let pend = |b: &DiagramBounds| pstart(b) + (if horizontal { b.width } else { b.height });
    if ranked_idx.len() < 2 {
        return ensure_sg_clearance(
            diagram, &items, &by_ep, nb, sb, gap, horizontal, reversed, &top_ids, &sgs, &sg_by_id,
        );
    }
    let ranked_ids: HashSet<String> = ranked_idx.iter().map(|i| items[*i].id.clone()).collect();
    let mut outgoing: OrderedMap<String, Vec<String>> = OrderedMap::default();
    for i in &ranked_idx {
        outgoing.insert(items[*i].id.clone(), vec![]);
    }
    for e in &diagram.edges {
        let (Some(f), Some(t)) = (by_ep.get(&e.from), by_ep.get(&e.to)) else {
            continue;
        };
        if f == t || !ranked_ids.contains(f) || !ranked_ids.contains(t) {
            continue;
        }
        let v = outgoing.get_mut(f).unwrap();
        if !v.contains(t) {
            v.push(t.clone());
        }
    }
    let ranks = rank_graph_components(
        &ranked_idx
            .iter()
            .map(|i| items[*i].id.clone())
            .collect::<Vec<_>>(),
        &outgoing,
    );
    for i in &ranked_idx {
        items[*i].rank = ranks.get(&items[*i].id).copied().unwrap_or(0);
    }
    let mut by_rank: OrderedMap<i32, Vec<usize>> = OrderedMap::default();
    for i in &ranked_idx {
        by_rank.entry(items[*i].rank).or_default().push(*i);
    }
    let mut rkeys: Vec<i32> = by_rank.keys().copied().collect();
    rkeys.sort();
    let mut prev_end: Option<i32> = None;
    let mut prev_items: Vec<usize> = Vec::new();
    let mut moved = false;
    for rank in &rkeys {
        let ritems = by_rank.get(rank).unwrap().clone();
        let start = ritems
            .iter()
            .map(|i| pstart(&top_bounds(&items[*i], nb, sb)))
            .min()
            .unwrap_or(0);
        let end = ritems
            .iter()
            .map(|i| pend(&top_bounds(&items[*i], nb, sb)))
            .max()
            .unwrap_or(0);
        let Some(pe) = prev_end else {
            prev_end = Some(end);
            prev_items = ritems.clone();
            continue;
        };
        let mut rgap = gap;
        for pi in &prev_items {
            for ci in &ritems {
                rgap = rgap.max(min_sg_edge_gap(
                    diagram,
                    &items[*pi].id,
                    &items[*ci].id,
                    &by_ep,
                    gap,
                    horizontal,
                ));
            }
        }
        let shift = (pe + rgap - start).max(0);
        if shift > 0 {
            moved = true;
            let off = if reversed { -shift } else { shift };
            for i in &ritems {
                let it = items[*i].clone();
                move_top_item(
                    &it,
                    if horizontal { off } else { 0 },
                    if horizontal { 0 } else { off },
                    nb,
                    sb,
                    &top_ids,
                    &sgs,
                    &sg_by_id,
                );
            }
        }
        prev_end = Some(end + shift);
        prev_items = ritems;
    }
    for rank in &rkeys {
        let mut ritems = by_rank.get(rank).unwrap().clone();
        ritems.sort_by_key(|i| {
            let b = top_bounds(&items[*i], nb, sb);
            if horizontal { b.top } else { b.left }
        });
        let mut ccursor: Option<i32> = None;
        for i in ritems {
            let b = top_bounds(&items[i], nb, sb);
            let (start, size) = (
                if horizontal { b.top } else { b.left },
                if horizontal { b.height } else { b.width },
            );
            let Some(cur) = ccursor else {
                ccursor = Some(start + size + gap);
                continue;
            };
            let shift = (cur - start).max(0);
            if shift > 0 {
                moved = true;
                let it = items[i].clone();
                move_top_item(
                    &it,
                    if horizontal { 0 } else { shift },
                    if horizontal { shift } else { 0 },
                    nb,
                    sb,
                    &top_ids,
                    &sgs,
                    &sg_by_id,
                );
            }
            ccursor = Some(start + shift + size + gap);
        }
    }
    if target_width.is_some() && !horizontal {
        for ri in 1..items.len() {
            for li in 0..ri {
                let intersects = items[li].node_ids.iter().any(|lid| {
                    let lb = nb.get(lid).unwrap().rect();
                    items[ri].node_ids.iter().any(|rid| {
                        let rb = nb.get(rid).unwrap().rect();
                        lb.left < rb.left + rb.width
                            && lb.left + lb.width > rb.left
                            && lb.top < rb.top + rb.height
                            && lb.top + lb.height > rb.top
                    })
                });
                if !intersects {
                    continue;
                }
                let lb = bounds_from_children(
                    &items[li]
                        .node_ids
                        .iter()
                        .map(|id| nb.get(id).unwrap().rect())
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                let rb = bounds_from_children(
                    &items[ri]
                        .node_ids
                        .iter()
                        .map(|id| nb.get(id).unwrap().rect())
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                let shift = if reversed {
                    lb.top - gap - (rb.top + rb.height)
                } else {
                    lb.top + lb.height + gap - rb.top
                };
                moved = moved || shift != 0;
                let it = items[ri].clone();
                move_top_item(&it, 0, shift, nb, sb, &top_ids, &sgs, &sg_by_id);
            }
        }
    }
    moved = ensure_sg_clearance(
        diagram, &items, &by_ep, nb, sb, gap, horizontal, reversed, &top_ids, &sgs, &sg_by_id,
    ) || moved;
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
