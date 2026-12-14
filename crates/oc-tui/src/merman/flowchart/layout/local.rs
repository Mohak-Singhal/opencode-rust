//! Subgraphs with their own direction, subgraph membership helpers, and graph components.

use super::bounds::{bounds_from_children, node_bounds_translate, subgraph_bound_from_children};
use super::ranked::layout_ranked_nodes;
use super::ranks::{floor_half, is_horizontal_direction};
use super::{OrderedMap, SUBGRAPH_PADDING_X};
use crate::merman::core::geometry::{DiagramBounds, Point};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartNode, FlowchartNodeBounds,
    FlowchartNodeSize, FlowchartSubgraph,
};
use std::collections::{HashMap, HashSet};

pub(super) fn layout_local_subgraph_directions(
    diagram: &FlowchartDiagram,
    node_bounds: &mut OrderedMap<String, FlowchartNodeBounds>,
    min_node_gap: i32,
    req_gap: i32,
    target_width: Option<i32>,
) -> Result<bool, String> {
    let mut wrapped = false;
    let sgs = diagram.subgraphs.clone();
    let sg_by_id: HashMap<String, FlowchartSubgraph> =
        sgs.iter().map(|s| (s.id.clone(), s.clone())).collect();
    for subgraph in sgs.iter().rev() {
        let Some(direction) = local_direction(subgraph, &sgs, &sg_by_id) else {
            continue;
        };
        if direction == diagram.direction {
            continue;
        }
        let items = local_items(diagram, subgraph, &sgs, node_bounds);
        if items.is_empty() {
            continue;
        }
        let Some(cur) = bounds_from_children(&items.iter().map(|i| i.bounds).collect::<Vec<_>>())
        else {
            continue;
        };
        let (local_diagram, item_sizes) = local_item_diagram(diagram, &items, direction);
        let (local_bounds, local_wrapped) = layout_ranked_nodes(
            &local_diagram,
            direction,
            &item_sizes,
            min_node_gap.max(SUBGRAPH_PADDING_X * 2 + 1),
            req_gap,
            target_width,
        );
        wrapped = wrapped || local_wrapped;
        let Some(extent) =
            bounds_from_children(&local_bounds.values().map(|b| b.rect()).collect::<Vec<_>>())
        else {
            continue;
        };
        let tl = cur.left + floor_half(cur.width - extent.width);
        let tt = cur.top + floor_half(cur.height - extent.height);
        let (dx, dy) = (tl - extent.left, tt - extent.top);
        let mut translations: OrderedMap<String, Point> = OrderedMap::default();
        for item in &items {
            let Some(b) = local_bounds.get(&item.id) else {
                continue;
            };
            for nid in &item.node_ids {
                translations.insert(
                    nid.clone(),
                    Point {
                        x: b.left + dx - item.bounds.left,
                        y: b.top + dy - item.bounds.top,
                    },
                );
            }
        }
        let group_offset = if target_width.is_some() {
            responsive_group_offset(diagram, node_bounds, &translations, min_node_gap).ok_or_else(
                || {
                    format!(
                        "Subgraph {} has no collision-free responsive position",
                        subgraph.id
                    )
                },
            )?
        } else {
            Point { x: 0, y: 0 }
        };
        for (nid, t) in &translations {
            if let Some(b) = node_bounds.get_mut(nid) {
                node_bounds_translate(b, t.x + group_offset.x, t.y + group_offset.y);
            }
        }
    }
    Ok(wrapped)
}

/// The subgraph's own direction, or that of its nearest directed ancestor when that ancestor has several
/// child subgraphs.
fn local_direction(
    subgraph: &FlowchartSubgraph,
    sgs: &[FlowchartSubgraph],
    sg_by_id: &HashMap<String, FlowchartSubgraph>,
) -> Option<FlowchartDirection> {
    let mut parent = subgraph.parent_id.as_ref().and_then(|p| sg_by_id.get(p));
    while let Some(cp) = parent
        && cp.direction.is_none()
    {
        parent = cp.parent_id.as_ref().and_then(|p| sg_by_id.get(p));
    }
    subgraph.direction.or_else(|| {
        parent.and_then(|par| {
            if sgs
                .iter()
                .filter(|c| c.parent_id.as_deref() == Some(par.id.as_str()))
                .count()
                > 1
            {
                par.direction
            } else {
                None
            }
        })
    })
}

/// One unit laid out inside a directed subgraph: a child subgraph or a direct node.
struct LocalItem {
    id: String,
    node_ids: Vec<String>,
    bounds: DiagramBounds,
    child_id: Option<String>,
}

fn local_items(
    diagram: &FlowchartDiagram,
    subgraph: &FlowchartSubgraph,
    sgs: &[FlowchartSubgraph],
    node_bounds: &OrderedMap<String, FlowchartNodeBounds>,
) -> Vec<LocalItem> {
    let children: Vec<FlowchartSubgraph> = sgs
        .iter()
        .filter(|c| c.parent_id.as_deref() == Some(subgraph.id.as_str()))
        .cloned()
        .collect();
    let covered: HashSet<String> = children
        .iter()
        .flat_map(|c| collect_subgraph_node_ids(diagram, &c.id))
        .collect();
    let mut items: Vec<LocalItem> = Vec::new();
    for child in &children {
        let nids = collect_subgraph_node_ids(diagram, &child.id);
        let content = bounds_from_children(
            &nids
                .iter()
                .filter_map(|id| node_bounds.get(id).map(|b| b.rect()))
                .collect::<Vec<_>>(),
        );
        if let Some(content) = content {
            let b = subgraph_bound_from_children(&child.id, &child.label, &[content]);
            items.push(LocalItem {
                id: format!("subgraph:{}", child.id),
                node_ids: nids,
                bounds: b.rect(),
                child_id: Some(child.id.clone()),
            });
        }
    }
    for nid in &subgraph.node_ids {
        if covered.contains(nid) {
            continue;
        }
        if let Some(b) = node_bounds.get(nid) {
            items.push(LocalItem {
                id: nid.clone(),
                node_ids: vec![nid.clone()],
                bounds: b.rect(),
                child_id: None,
            });
        }
    }
    items
}

/// A diagram with one box node per item (edges remapped to their items) and the items' sizes.
fn local_item_diagram(
    diagram: &FlowchartDiagram,
    items: &[LocalItem],
    direction: FlowchartDirection,
) -> (FlowchartDiagram, OrderedMap<String, FlowchartNodeSize>) {
    let mut by_ep: HashMap<String, String> = HashMap::new();
    for item in items {
        for nid in &item.node_ids {
            by_ep.insert(nid.clone(), item.id.clone());
        }
        if let Some(cid) = &item.child_id {
            by_ep.insert(cid.clone(), item.id.clone());
            for nested in collect_descendant_subgraph_ids(diagram, cid) {
                by_ep.insert(nested, item.id.clone());
            }
        }
    }
    let local_nodes: Vec<FlowchartNode> = items
        .iter()
        .map(|i| FlowchartNode {
            id: i.id.clone(),
            label: i.id.clone(),
            shape: super::super::types::FlowchartNodeShape::Box,
        })
        .collect();
    let local_edges: Vec<FlowchartEdge> = diagram
        .edges
        .iter()
        .filter_map(|e| {
            let f = by_ep.get(&e.from)?;
            let t = by_ep.get(&e.to)?;
            if f == t {
                return None;
            }
            let mut n = e.clone();
            n.from = f.clone();
            n.to = t.clone();
            Some(n)
        })
        .collect();
    let local_diagram = FlowchartDiagram {
        direction,
        nodes: local_nodes,
        edges: local_edges,
        subgraphs: vec![],
    };
    let item_sizes: OrderedMap<String, FlowchartNodeSize> = items
        .iter()
        .map(|i| {
            (
                i.id.clone(),
                FlowchartNodeSize {
                    width: i.bounds.width,
                    height: i.bounds.height,
                    lines: vec![i.id.clone()],
                },
            )
        })
        .collect();
    (local_diagram, item_sizes)
}

/// With a target width: an offset (searched outward up to 1000 cells) that keeps the translated nodes clear
/// of all other nodes; `None` when there is none.
fn responsive_group_offset(
    diagram: &FlowchartDiagram,
    node_bounds: &OrderedMap<String, FlowchartNodeBounds>,
    translations: &OrderedMap<String, Point>,
    min_node_gap: i32,
) -> Option<Point> {
    let group_offset = Point { x: 0, y: 0 };
    let local_ids: HashSet<String> = translations.keys().cloned().collect();
    let external: Vec<DiagramBounds> = node_bounds
        .iter()
        .filter(|(id, _)| !local_ids.contains(*id))
        .map(|(_, b)| b.rect())
        .collect();
    let moved: Vec<(DiagramBounds, Point)> = translations
        .iter()
        .filter_map(|(id, t)| node_bounds.get(id).map(|b| (b.rect(), *t)))
        .collect();
    let overlaps = |off: Point| -> bool {
        moved.iter().any(|(b, t)| {
            let l = b.left + t.x + off.x;
            let tp = b.top + t.y + off.y;
            external.iter().any(|o| {
                l < o.left + o.width + min_node_gap
                    && l + b.width + min_node_gap > o.left
                    && tp < o.top + o.height + min_node_gap
                    && tp + b.height + min_node_gap > o.top
            })
        })
    };
    if !overlaps(group_offset) {
        return Some(group_offset);
    }
    let vertical = !is_horizontal_direction(diagram.direction);
    let sign = if diagram.direction == FlowchartDirection::Rl
        || diagram.direction == FlowchartDirection::Bt
    {
        -1
    } else {
        1
    };
    for dist in 1..1000 {
        let cands = if vertical {
            vec![
                Point {
                    x: 0,
                    y: sign * dist,
                },
                Point {
                    x: 0,
                    y: -sign * dist,
                },
                Point { x: dist, y: 0 },
                Point { x: -dist, y: 0 },
            ]
        } else {
            vec![
                Point {
                    x: sign * dist,
                    y: 0,
                },
                Point {
                    x: -sign * dist,
                    y: 0,
                },
                Point { x: 0, y: dist },
                Point { x: 0, y: -dist },
            ]
        };
        for c in cands {
            if !overlaps(c) {
                return Some(c);
            }
        }
    }
    None
}

fn collect_descendant_subgraph_ids(diagram: &FlowchartDiagram, id: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for child in &diagram.subgraphs {
        if child.parent_id.as_deref() != Some(id) {
            continue;
        }
        if !ids.contains(&child.id) {
            ids.push(child.id.clone());
        }
        for n in collect_descendant_subgraph_ids(diagram, &child.id.clone()) {
            if !ids.contains(&n) {
                ids.push(n);
            }
        }
    }
    ids
}
pub(super) fn subgraph_contains_endpoint(
    diagram: &FlowchartDiagram,
    sg: &FlowchartSubgraph,
    ep: &str,
) -> bool {
    collect_subgraph_node_ids(diagram, &sg.id)
        .iter()
        .any(|i| i == ep)
        || collect_descendant_subgraph_ids(diagram, &sg.id)
            .iter()
            .any(|i| i == ep)
}
pub(super) fn edge_direction(diagram: &FlowchartDiagram, e: &FlowchartEdge) -> FlowchartDirection {
    for sg in diagram.subgraphs.iter().rev() {
        let Some(d) = sg.direction else { continue };
        if subgraph_contains_endpoint(diagram, sg, &e.from)
            && subgraph_contains_endpoint(diagram, sg, &e.to)
        {
            return d;
        }
    }
    diagram.direction
}
pub(super) fn collect_subgraph_node_ids(diagram: &FlowchartDiagram, sgid: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for sg in &diagram.subgraphs {
        if sg.id != sgid && sg.parent_id.as_deref() != Some(sgid) {
            continue;
        }
        for nid in &sg.node_ids {
            if !out.contains(nid) {
                out.push(nid.clone());
            }
        }
        if sg.parent_id.as_deref() == Some(sgid) {
            for nid in collect_subgraph_node_ids(diagram, &sg.id.clone()) {
                if !out.contains(&nid) {
                    out.push(nid);
                }
            }
        }
    }
    out
}

pub(super) fn rank_graph_components(
    ids: &[String],
    outgoing: &OrderedMap<String, Vec<String>>,
) -> OrderedMap<String, i32> {
    let mut reachable: HashMap<String, HashSet<String>> = HashMap::new();
    for id in ids {
        let mut seen: HashSet<String> = HashSet::new();
        let mut q = vec![id.clone()];
        let mut i = 0;
        while i < q.len() {
            let c = q[i].clone();
            i += 1;
            if seen.contains(&c) {
                continue;
            }
            seen.insert(c.clone());
            if let Some(n) = outgoing.get(&c) {
                q.extend(n.iter().cloned());
            }
        }
        reachable.insert(id.clone(), seen);
    }
    let mut comp_by: HashMap<String, usize> = HashMap::new();
    let mut comps: Vec<Vec<String>> = Vec::new();
    for id in ids {
        if comp_by.contains_key(id) {
            continue;
        }
        let comp: Vec<String> = ids
            .iter()
            .filter(|c| {
                !comp_by.contains_key(*c)
                    && reachable.get(id).is_some_and(|s| s.contains(*c))
                    && reachable.get(*c).is_some_and(|s| s.contains(id))
            })
            .cloned()
            .collect();
        let ci = comps.len();
        for m in &comp {
            comp_by.insert(m.clone(), ci);
        }
        comps.push(comp);
    }
    let mut comp_out: Vec<Vec<usize>> = vec![vec![]; comps.len()];
    let mut incoming: Vec<i32> = vec![0; comps.len()];
    for (from, targets) in outgoing {
        if let Some(&fc) = comp_by.get(from) {
            for to in targets {
                if let Some(&tc) = comp_by.get(to) {
                    if fc == tc || comp_out[fc].contains(&tc) {
                        continue;
                    }
                    comp_out[fc].push(tc);
                    incoming[tc] += 1;
                }
            }
        }
    }
    let mut ranks: HashMap<usize, i32> = HashMap::new();
    let mut q: Vec<usize> = (0..comps.len()).filter(|i| incoming[*i] == 0).collect();
    for c in &q {
        ranks.insert(*c, 0);
    }
    let mut i = 0;
    while i < q.len() {
        let c = q[i];
        i += 1;
        for to in comp_out[c].clone() {
            let v = ranks
                .get(&to)
                .copied()
                .unwrap_or(0)
                .max(ranks.get(&c).copied().unwrap_or(0) + 1);
            ranks.insert(to, v);
            incoming[to] -= 1;
            if incoming[to] == 0 {
                q.push(to);
            }
        }
    }
    let mut out: OrderedMap<String, i32> = OrderedMap::default();
    for id in ids {
        out.insert(
            id.clone(),
            comp_by
                .get(id)
                .and_then(|c| ranks.get(c).copied())
                .unwrap_or(0),
        );
    }
    out
}
