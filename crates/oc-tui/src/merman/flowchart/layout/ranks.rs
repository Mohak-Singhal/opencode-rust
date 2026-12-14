//! Node ranking, node sizes, and per-rank gap computation.

use super::local::{collect_subgraph_node_ids, subgraph_contains_endpoint};
use super::{
    MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP, MIN_SUBGRAPH_VERTICAL_EDGE_GAP, OrderedMap,
    SUBGRAPH_PADDING_TOP, SUBGRAPH_PADDING_X,
};
use crate::merman::core::text::{diagram_text_width, measure_diagram_text_box};
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::flowchart::labels::{
    flowchart_horizontal_label_rank_gap, flowchart_label_width,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartNode, FlowchartNodeSize,
    FlowchartSubgraph,
};
use std::collections::{HashMap, HashSet};

pub(super) fn floor_half(v: i32) -> i32 {
    v.div_euclid(2)
}

struct EndpointRankSpan {
    start_rank: i32,
    end_rank: i32,
    unshared: Vec<FlowchartSubgraph>,
}

fn endpoint_rank_span(
    diagram: &FlowchartDiagram,
    edge: &FlowchartEdge,
    nr: &OrderedMap<String, i32>,
    node_ids: &HashSet<String>,
) -> Option<EndpointRankSpan> {
    let ranks_of = |ep: &str| -> Vec<i32> {
        let ids: Vec<String> = if node_ids.contains(ep) {
            vec![ep.to_string()]
        } else {
            collect_subgraph_node_ids(diagram, ep)
        };
        ids.iter().filter_map(|id| nr.get(id).copied()).collect()
    };
    let fr = ranks_of(&edge.from);
    let tr = ranks_of(&edge.to);
    if fr.is_empty() || tr.is_empty() {
        return None;
    }
    let (fs, fe, rs, re) = (
        *fr.iter().max().expect("fr is non-empty"),
        *tr.iter().min().expect("tr is non-empty"),
        *tr.iter().max().expect("tr is non-empty"),
        *fr.iter().min().expect("fr is non-empty"),
    );
    let span = if fs < fe {
        Some((fs, fe))
    } else if rs < re {
        Some((rs, re))
    } else {
        None
    }?;
    let has_sg = !node_ids.contains(&edge.from) || !node_ids.contains(&edge.to);
    let unshared = if has_sg {
        diagram
            .subgraphs
            .iter()
            .filter(|sg| {
                let cf = sg.id == edge.from || subgraph_contains_endpoint(diagram, sg, &edge.from);
                let ct = sg.id == edge.to || subgraph_contains_endpoint(diagram, sg, &edge.to);
                cf != ct
            })
            .cloned()
            .collect()
    } else {
        vec![]
    };
    Some(EndpointRankSpan {
        start_rank: span.0,
        end_rank: span.1,
        unshared,
    })
}

fn ensure_rank_span_gap(gaps: &mut [i32], si: usize, ei: usize, req: i32) {
    let (low, high) = (si.min(ei), si.max(ei));
    if low == high {
        return;
    }
    if high - low == 1 {
        gaps[low] = gaps[low].max(req);
        return;
    }
    let cur: i32 = gaps[low..high].iter().sum();
    if cur < req {
        gaps[high - 1] += req - cur;
    }
}

pub(super) fn horizontal_rank_gaps(
    diagram: &FlowchartDiagram,
    nr: &OrderedMap<String, i32>,
    keys: &[i32],
    fb: i32,
) -> Vec<i32> {
    let mut gaps = vec![fb; keys.len().saturating_sub(1)];
    let idx: HashMap<i32, usize> = keys.iter().enumerate().map(|(i, r)| (*r, i)).collect();
    let node_ids = diagram.node_ids();
    for e in &diagram.edges {
        if e.order_only {
            continue;
        }
        let has_sg = !node_ids.contains(&e.from) || !node_ids.contains(&e.to);
        if e.label.is_empty() && !has_sg {
            continue;
        }
        if !has_sg {
            let (Some(fi), Some(ti)) = (
                nr.get(&e.from).and_then(|r| idx.get(r)).copied(),
                nr.get(&e.to).and_then(|r| idx.get(r)).copied(),
            ) else {
                continue;
            };
            if fi == ti {
                continue;
            }
            let lg =
                flowchart_horizontal_label_rank_gap(flowchart_label_width(&e.label, visual_length));
            for gap in &mut gaps[fi.min(ti)..fi.max(ti)] {
                *gap = (*gap).max(lg);
            }
            continue;
        }
        let Some(span) = endpoint_rank_span(diagram, e, nr, &node_ids) else {
            continue;
        };
        let (Some(&si), Some(&ei)) = (idx.get(&span.start_rank), idx.get(&span.end_rank)) else {
            continue;
        };
        let padding = span.unshared.len() as i32 * SUBGRAPH_PADDING_X;
        let clearance = if !e.label.is_empty() {
            MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP.max(flowchart_horizontal_label_rank_gap(
                flowchart_label_width(&e.label, visual_length),
            ))
        } else {
            MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP
        };
        ensure_rank_span_gap(&mut gaps, si, ei, padding + clearance);
    }
    gaps
}

pub(super) fn vertical_rank_gaps(
    diagram: &FlowchartDiagram,
    nr: &OrderedMap<String, i32>,
    keys: &[i32],
    fb: i32,
) -> Vec<i32> {
    let mut gaps = vec![fb; keys.len().saturating_sub(1)];
    let idx: HashMap<i32, usize> = keys.iter().enumerate().map(|(i, r)| (*r, i)).collect();
    let node_ids = diagram.node_ids();
    for e in &diagram.edges {
        if e.order_only {
            continue;
        }
        let has_sg = !node_ids.contains(&e.from) || !node_ids.contains(&e.to);
        if e.label.is_empty() && !has_sg {
            continue;
        }
        if !has_sg {
            let (Some(fi), Some(ti)) = (
                nr.get(&e.from).and_then(|r| idx.get(r)).copied(),
                nr.get(&e.to).and_then(|r| idx.get(r)).copied(),
            ) else {
                continue;
            };
            if fi == ti {
                continue;
            }
            let lh = split_diagram_lines(&e.label).len() as i32;
            for gap in &mut gaps[fi.min(ti)..fi.max(ti)] {
                *gap = (*gap).max(lh + 2);
            }
            continue;
        }
        let Some(span) = endpoint_rank_span(diagram, e, nr, &node_ids) else {
            continue;
        };
        let (Some(&si), Some(&ei)) = (idx.get(&span.start_rank), idx.get(&span.end_rank)) else {
            continue;
        };
        let padding: i32 = span
            .unshared
            .iter()
            .map(|sg| SUBGRAPH_PADDING_TOP.max(split_diagram_lines(&sg.label).len() as i32))
            .sum();
        let clearance = if !e.label.is_empty() {
            MIN_SUBGRAPH_VERTICAL_EDGE_GAP.max(split_diagram_lines(&e.label).len() as i32 + 2)
        } else {
            MIN_SUBGRAPH_VERTICAL_EDGE_GAP
        };
        ensure_rank_span_gap(&mut gaps, si, ei, padding + clearance);
    }
    gaps
}

pub(super) fn is_horizontal_direction(d: FlowchartDirection) -> bool {
    d.is_horizontal()
}
pub fn visual_length(v: &str) -> i32 {
    diagram_text_width(v)
}
pub fn normalize_positive_int(v: Option<i32>, fb: i32) -> i32 {
    v.map(|x| x.max(1)).unwrap_or(fb)
}

pub(super) fn node_size(node: &FlowchartNode) -> FlowchartNodeSize {
    let m = measure_diagram_text_box(&node.label, 2, 0, None);
    let inner = m.width - 4;
    let lines = m.lines;
    let lc = lines.len() as i32;
    match node.shape {
        super::super::types::FlowchartNodeShape::Decision => {
            let w = inner + 6;
            FlowchartNodeSize {
                width: if w % 2 == 0 { w + 1 } else { w },
                height: (lc + 4).max(5),
                lines,
            }
        }
        super::super::types::FlowchartNodeShape::Database => FlowchartNodeSize {
            width: inner + 4,
            height: lc + 4,
            lines,
        },
        super::super::types::FlowchartNodeShape::Subroutine => FlowchartNodeSize {
            width: inner + 6,
            height: lc + 2,
            lines,
        },
        _ => FlowchartNodeSize {
            width: inner + 4,
            height: lc + 2,
            lines,
        },
    }
}

pub(super) fn rank_nodes(diagram: &FlowchartDiagram) -> OrderedMap<String, i32> {
    let mut ranks: OrderedMap<String, i32> = OrderedMap::default();
    let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
    let mut incoming: HashSet<String> = HashSet::new();
    let mut counts: OrderedMap<String, i32> =
        diagram.nodes.iter().map(|n| (n.id.clone(), 0)).collect();
    let node_ids = diagram.node_ids();
    let sg_by_id: HashMap<String, FlowchartSubgraph> = diagram
        .subgraphs
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let inside = |ep: &str, sgid: &str| {
        sg_by_id
            .get(sgid)
            .is_some_and(|sg| subgraph_contains_endpoint(diagram, sg, ep))
    };
    let exit_nodes = |sgid: &str| -> Vec<String> {
        let members = collect_subgraph_node_ids(diagram, sgid);
        let mut has_out: HashSet<String> = HashSet::new();
        for e in &diagram.edges {
            if e.from == e.to || !inside(&e.from, sgid) || !inside(&e.to, sgid) {
                continue;
            }
            let srcs: Vec<String> = if node_ids.contains(&e.from) {
                vec![e.from.clone()]
            } else {
                collect_subgraph_node_ids(diagram, &e.from)
            };
            has_out.extend(srcs);
        }
        let exits: Vec<String> = members
            .iter()
            .filter(|id| !has_out.contains(*id))
            .cloned()
            .collect();
        if exits.is_empty() { members } else { exits }
    };
    let entry_nodes = |sgid: &str| -> Vec<String> {
        let members = collect_subgraph_node_ids(diagram, sgid);
        let mut has_in: HashSet<String> = HashSet::new();
        for e in &diagram.edges {
            if e.from == e.to || !inside(&e.from, sgid) || !inside(&e.to, sgid) {
                continue;
            }
            let tgts: Vec<String> = if node_ids.contains(&e.to) {
                vec![e.to.clone()]
            } else {
                collect_subgraph_node_ids(diagram, &e.to)
            };
            has_in.extend(tgts);
        }
        let entries: Vec<String> = members
            .iter()
            .filter(|id| !has_in.contains(*id))
            .cloned()
            .collect();
        if entries.is_empty() { members } else { entries }
    };
    let mut rank_edges: Vec<FlowchartEdge> = Vec::new();
    for e in &diagram.edges {
        if node_ids.contains(&e.from) && node_ids.contains(&e.to) {
            rank_edges.push(e.clone());
            continue;
        }
        let froms: Vec<String> = if node_ids.contains(&e.from) {
            vec![e.from.clone()]
        } else {
            exit_nodes(&e.from)
        };
        let tos: Vec<String> = if node_ids.contains(&e.to) {
            vec![e.to.clone()]
        } else {
            entry_nodes(&e.to)
        };
        for f in &froms {
            for t in &tos {
                let mut n = e.clone();
                n.from = f.clone();
                n.to = t.clone();
                rank_edges.push(n);
            }
        }
    }
    for e in &rank_edges {
        outgoing
            .entry(e.from.clone())
            .or_default()
            .push(e.to.clone());
        incoming.insert(e.to.clone());
        *counts.entry(e.to.clone()).or_insert(0) += 1;
    }
    let mut starts: Vec<String> = diagram
        .nodes
        .iter()
        .filter(|n| !incoming.contains(&n.id))
        .map(|n| n.id.clone())
        .collect();
    if starts.is_empty()
        && let Some(f) = diagram.nodes.first()
    {
        starts.push(f.id.clone());
    }
    let mut queue = starts.clone();
    for id in &starts {
        ranks.insert(id.clone(), 0);
    }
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
    for n in &diagram.nodes {
        if !ranks.contains_key(&n.id) {
            let v = ranks.len() as i32;
            ranks.insert(n.id.clone(), v);
        }
    }
    let mut acyclic: OrderedMap<String, i32> = OrderedMap::default();
    let mut aq: Vec<String> = diagram
        .nodes
        .iter()
        .filter(|n| counts.get(&n.id).copied().unwrap_or(0) == 0)
        .map(|n| n.id.clone())
        .collect();
    for id in &aq {
        acyclic.insert(id.clone(), 0);
    }
    let mut qi = 0;
    while qi < aq.len() {
        let id = aq[qi].clone();
        qi += 1;
        let rank = acyclic.get(&id).copied().unwrap_or(0);
        for to in outgoing.get(&id).cloned().unwrap_or_default() {
            let v = acyclic.get(&to).copied().unwrap_or(0).max(rank + 1);
            acyclic.insert(to.clone(), v);
            let rem = counts.get(&to).copied().unwrap_or(0) - 1;
            counts.insert(to.clone(), rem);
            if rem == 0 {
                aq.push(to);
            }
        }
    }
    for (id, r) in acyclic {
        ranks.insert(id, r);
    }
    ranks
}
