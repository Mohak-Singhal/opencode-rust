//! The individual passes of `separate_top_level_items`: item collection, ranking and per-axis separation.

use super::super::OrderedMap;
use super::super::bounds::bounds_from_children;
use super::super::local::{collect_subgraph_node_ids, rank_graph_components};
use super::{Sep, TopItem, top_bounds, top_level_of};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartNodeBounds, FlowchartSubgraph, FlowchartSubgraphBounds,
};
use std::collections::{HashMap, HashSet};

/// Top-level subgraphs and uncovered nodes as movable items, plus the top-level item of every endpoint.
pub(super) fn collect_top_items(
    diagram: &FlowchartDiagram,
    nb: &OrderedMap<String, FlowchartNodeBounds>,
    sb: &OrderedMap<String, FlowchartSubgraphBounds>,
    sgs: &[FlowchartSubgraph],
    sg_by_id: &HashMap<String, FlowchartSubgraph>,
) -> (Vec<TopItem>, HashMap<String, String>) {
    let mut covered: HashSet<String> = HashSet::new();
    let mut items: Vec<TopItem> = Vec::new();
    let mut by_ep: HashMap<String, String> = HashMap::new();
    for sg in sgs {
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
    for sg in sgs {
        let t = top_level_of(sg_by_id, &sg.id);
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
    (items, by_ep)
}

/// With subgraph-local directions: rank all items, sort them, and lay them out in one row along the main axis.
pub(super) fn separate_local_items(
    sep: &Sep,
    items: &mut [TopItem],
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
) -> bool {
    let (diagram, by_ep, gap, horizontal) = (sep.diagram, &sep.by_ep, sep.gap, sep.horizontal);
    let mut outgoing: OrderedMap<String, Vec<String>> = OrderedMap::default();
    for it in items.iter() {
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
    for item in items.iter() {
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
            .map(|p| sep.edge_gap(p, &item.id).max(sep.edge_gap(&item.id, p)))
            .unwrap_or(gap);
        let shift = cur + pair - start;
        moved = moved || shift != 0;
        let it = item.clone();
        sep.move_item(
            &it,
            if horizontal { shift } else { 0 },
            if horizontal { 0 } else { shift },
            nb,
            sb,
        );
        cursor = Some(start + shift + size);
        prev_id = Some(item.id.clone());
    }
    moved
}

/// Ranks the top-level subgraphs by their connecting edges; returns item indices grouped by rank.
pub(super) fn rank_top_items(
    sep: &Sep,
    items: &mut [TopItem],
    ranked_idx: &[usize],
) -> OrderedMap<i32, Vec<usize>> {
    let by_ep = &sep.by_ep;
    let ranked_ids: HashSet<String> = ranked_idx.iter().map(|i| items[*i].id.clone()).collect();
    let mut outgoing: OrderedMap<String, Vec<String>> = OrderedMap::default();
    for i in ranked_idx {
        outgoing.insert(items[*i].id.clone(), vec![]);
    }
    for e in &sep.diagram.edges {
        let (Some(f), Some(t)) = (by_ep.get(&e.from), by_ep.get(&e.to)) else {
            continue;
        };
        if f == t || !ranked_ids.contains(f) || !ranked_ids.contains(t) {
            continue;
        }
        let Some(v) = outgoing.get_mut(f) else {
            continue;
        };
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
    for i in ranked_idx {
        items[*i].rank = ranks.get(&items[*i].id).copied().unwrap_or(0);
    }
    let mut by_rank: OrderedMap<i32, Vec<usize>> = OrderedMap::default();
    for i in ranked_idx {
        by_rank.entry(items[*i].rank).or_default().push(*i);
    }
    by_rank
}

/// Pushes each rank past the previous one along the main axis, leaving room for edge labels.
pub(super) fn separate_ranks_along(
    sep: &Sep,
    items: &[TopItem],
    by_rank: &OrderedMap<i32, Vec<usize>>,
    rkeys: &[i32],
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
) -> bool {
    let (gap, horizontal, reversed) = (sep.gap, sep.horizontal, sep.reversed);
    let mut prev_end: Option<i32> = None;
    let mut prev_items: Vec<usize> = Vec::new();
    let mut moved = false;
    for rank in rkeys {
        let ritems = by_rank
            .get(rank)
            .expect("ranks come from by_rank keys")
            .clone();
        let start = ritems
            .iter()
            .map(|i| sep.pstart(&top_bounds(&items[*i], nb, sb)))
            .min()
            .unwrap_or(0);
        let end = ritems
            .iter()
            .map(|i| sep.pend(&top_bounds(&items[*i], nb, sb)))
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
                rgap = rgap.max(sep.edge_gap(&items[*pi].id, &items[*ci].id));
            }
        }
        let shift = (pe + rgap - start).max(0);
        if shift > 0 {
            moved = true;
            let off = if reversed { -shift } else { shift };
            for i in &ritems {
                let it = items[*i].clone();
                sep.move_item(
                    &it,
                    if horizontal { off } else { 0 },
                    if horizontal { 0 } else { off },
                    nb,
                    sb,
                );
            }
        }
        prev_end = Some(end + shift);
        prev_items = ritems;
    }
    moved
}

/// Stacks the items within each rank along the cross axis so they do not overlap.
pub(super) fn separate_ranks_across(
    sep: &Sep,
    items: &[TopItem],
    by_rank: &OrderedMap<i32, Vec<usize>>,
    rkeys: &[i32],
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
) -> bool {
    let (gap, horizontal) = (sep.gap, sep.horizontal);
    let mut moved = false;
    for rank in rkeys {
        let mut ritems = by_rank
            .get(rank)
            .expect("ranks come from by_rank keys")
            .clone();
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
                sep.move_item(
                    &it,
                    if horizontal { 0 } else { shift },
                    if horizontal { shift } else { 0 },
                    nb,
                    sb,
                );
            }
            ccursor = Some(start + shift + size + gap);
        }
    }
    moved
}

/// With a target width (vertical layouts): moves later items below earlier ones whose nodes they overlap.
pub(super) fn resolve_wrapped_overlaps(
    sep: &Sep,
    items: &[TopItem],
    nb: &mut OrderedMap<String, FlowchartNodeBounds>,
    sb: &mut OrderedMap<String, FlowchartSubgraphBounds>,
) -> bool {
    let (gap, reversed) = (sep.gap, sep.reversed);
    let mut moved = false;
    for ri in 1..items.len() {
        for li in 0..ri {
            let intersects = items[li].node_ids.iter().any(|lid| {
                let lb = nb
                    .get(lid)
                    .expect("nb holds bounds for every placed id")
                    .rect();
                items[ri].node_ids.iter().any(|rid| {
                    let rb = nb
                        .get(rid)
                        .expect("nb holds bounds for every placed id")
                        .rect();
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
                    .map(|id| {
                        nb.get(id)
                            .expect("nb holds bounds for every placed id")
                            .rect()
                    })
                    .collect::<Vec<_>>(),
            )
            .expect("item list is non-empty");
            let rb = bounds_from_children(
                &items[ri]
                    .node_ids
                    .iter()
                    .map(|id| {
                        nb.get(id)
                            .expect("nb holds bounds for every placed id")
                            .rect()
                    })
                    .collect::<Vec<_>>(),
            )
            .expect("item list is non-empty");
            let shift = if reversed {
                lb.top - gap - (rb.top + rb.height)
            } else {
                lb.top + lb.height + gap - rb.top
            };
            moved = moved || shift != 0;
            let it = items[ri].clone();
            sep.move_item(&it, 0, shift, nb, sb);
        }
    }
    moved
}
