//! Port of upstream `flowchart/layout.ts`.
use super::labels::{
    flowchart_horizontal_label_rank_gap, flowchart_label_width, flowchart_route_label_layout,
    flowchart_vertical_branch_label_gap,
};
use super::options::FlowchartDiagramRenderOptions;
use super::routing::{
    avoid_flowchart_frame_borders, flowchart_source_connector, route_flowchart_edges,
};
use super::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute,
    FlowchartEndpointBounds, FlowchartNode, FlowchartNodeBounds, FlowchartNodeSize, FlowchartPoint,
    FlowchartSubgraph, FlowchartSubgraphBounds, LabelSide,
};
use crate::merman::core::geometry::{
    DiagramBounds, Point, diagram_bounds_from_bounds, diagram_bounds_from_points, point,
    segment_between, segment_span, translate_diagram_bounds,
};
use crate::merman::core::text::{
    diagram_text_width, measure_diagram_text_box, split_diagram_lines,
};
use std::collections::{HashMap, HashSet};

pub const DEFAULT_MIN_NODE_GAP: i32 = 5;
pub const DEFAULT_MIN_BRANCH_LABEL_GAP: i32 = 12;
const DEFAULT_MAX_UNLABELED_RANK_WIDTH: i32 = 120;
pub const DEFAULT_MIN_RANK_GAP: i32 = 7;
pub const DEFAULT_MIN_VERTICAL_RANK_GAP: i32 = 4;
pub const COMPACT_MIN_RANK_GAP: i32 = 4;
pub const COMPACT_MIN_VERTICAL_RANK_GAP: i32 = 2;
const SUBGRAPH_PADDING_X: i32 = 2;
const SUBGRAPH_PADDING_TOP: i32 = 1;
const SUBGRAPH_PADDING_BOTTOM: i32 = 1;
const MIN_SUBGRAPH_VERTICAL_EDGE_GAP: i32 = 3;
const MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP: i32 = 4;

pub type OrderedMap<K, V> = indexmap::IndexMap<K, V>;

#[derive(Clone, Debug)]
pub struct FlowchartLayout {
    pub diagram: FlowchartDiagram,
    pub bounds: OrderedMap<String, FlowchartNodeBounds>,
    pub routes: Vec<FlowchartEdgeRoute>,
    pub subgraph_bounds: OrderedMap<String, FlowchartSubgraphBounds>,
    pub width: i32,
    pub height: i32,
}

fn floor_half(v: i32) -> i32 {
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
        *fr.iter().max().unwrap(),
        *tr.iter().min().unwrap(),
        *tr.iter().max().unwrap(),
        *fr.iter().min().unwrap(),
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

fn horizontal_rank_gaps(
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
            for i in fi.min(ti)..fi.max(ti) {
                gaps[i] = gaps[i].max(lg);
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

fn vertical_rank_gaps(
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
            for i in fi.min(ti)..fi.max(ti) {
                gaps[i] = gaps[i].max(lh + 2);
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

fn is_horizontal_direction(d: FlowchartDirection) -> bool {
    d.is_horizontal()
}
pub fn visual_length(v: &str) -> i32 {
    diagram_text_width(v)
}
pub fn normalize_positive_int(v: Option<i32>, fb: i32) -> i32 {
    v.map(|x| x.max(1)).unwrap_or(fb)
}

fn node_size(node: &FlowchartNode) -> FlowchartNodeSize {
    let m = measure_diagram_text_box(&node.label, 2, 0, None);
    let inner = m.width - 4;
    let lines = m.lines;
    let lc = lines.len() as i32;
    match node.shape {
        super::types::FlowchartNodeShape::Decision => {
            let w = inner + 6;
            FlowchartNodeSize {
                width: if w % 2 == 0 { w + 1 } else { w },
                height: (lc + 4).max(5),
                lines,
            }
        }
        super::types::FlowchartNodeShape::Database => FlowchartNodeSize {
            width: inner + 4,
            height: lc + 4,
            lines,
        },
        super::types::FlowchartNodeShape::Subroutine => FlowchartNodeSize {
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

fn rank_nodes(diagram: &FlowchartDiagram) -> OrderedMap<String, i32> {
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

fn translate_bounds(b: &mut DiagramBounds, dx: i32, dy: i32) {
    translate_diagram_bounds(b, dx, dy)
}
fn node_bounds_translate(b: &mut FlowchartNodeBounds, dx: i32, dy: i32) {
    let mut r = b.rect();
    translate_bounds(&mut r, dx, dy);
    b.left = r.left;
    b.top = r.top;
    b.center_x = r.center_x;
    b.center_y = r.center_y;
}
fn translate_routes(routes: &mut [FlowchartEdgeRoute], dx: i32, dy: i32) {
    for r in routes.iter_mut() {
        for p in r.points.iter_mut() {
            p.x += dx;
            p.y += dy;
        }
        if let Some(lp) = &mut r.label_point {
            lp.x += dx;
            lp.y += dy;
        }
    }
}
fn freeze_route_label_points(routes: &mut [FlowchartEdgeRoute]) {
    for r in routes.iter_mut() {
        if r.edge.label.is_empty() || r.label_point.is_some() {
            continue;
        }
        r.label_point = Some(
            super::labels::flowchart_edge_label_layout(
                &r.points,
                &r.edge.label,
                visual_length,
                r.label_axis,
                None,
            )
            .point,
        );
    }
}
fn bounds_from_children(ch: &[DiagramBounds]) -> Option<DiagramBounds> {
    diagram_bounds_from_bounds(ch)
}

fn subgraph_bound_from_children(
    id: &str,
    label: &str,
    children: &[DiagramBounds],
) -> FlowchartSubgraphBounds {
    let ll = split_diagram_lines(label);
    let lh = ll.len() as i32;
    let mut left = children.iter().map(|c| c.left).min().unwrap_or(0) - SUBGRAPH_PADDING_X;
    let top = children.iter().map(|c| c.top).min().unwrap_or(0) - SUBGRAPH_PADDING_TOP.max(lh);
    let mut right =
        children.iter().map(|c| c.left + c.width).max().unwrap_or(0) + SUBGRAPH_PADDING_X;
    let bottom = children.iter().map(|c| c.top + c.height).max().unwrap_or(0)
        + SUBGRAPH_PADDING_BOTTOM.max(lh);
    let minw = ll.iter().map(|l| visual_length(l)).max().unwrap_or(0) + 5;
    if right - left < minw {
        let extra = minw - (right - left);
        left -= extra / 2;
        right += (extra + 1) / 2;
    }
    let w = right - left;
    let h = (bottom - top).max(3);
    FlowchartSubgraphBounds {
        id: id.into(),
        label: label.into(),
        left,
        top,
        width: w,
        height: h,
        center_x: left + w / 2,
        center_y: top + h / 2,
        label_side: LabelSide::Top,
    }
}

fn spans_overlap(a: i32, b: i32, c: i32, d: i32) -> bool {
    a <= d && c <= b
}
fn label_slot(b: &FlowchartSubgraphBounds, side: LabelSide) -> DiagramBounds {
    let lines = split_diagram_lines(&b.label);
    let left = b.left + 2;
    let h = lines.len() as i32;
    let top = if side == LabelSide::Top {
        b.top
    } else {
        b.top + b.height - h
    };
    let w = lines
        .iter()
        .map(|l| visual_length(&format!(" {l} ")))
        .max()
        .unwrap_or(0);
    DiagramBounds {
        left,
        top,
        width: w,
        height: h,
        center_x: left + w / 2,
        center_y: top + h / 2,
    }
}
fn segment_overlaps_slot(from: FlowchartPoint, to: FlowchartPoint, slot: &DiagramBounds) -> bool {
    let Some(seg) = segment_between(from, to) else {
        return false;
    };
    let sr = slot.left + slot.width - 1;
    let sb = slot.top + slot.height - 1;
    let span = segment_span(&seg);
    if seg.axis == crate::merman::core::geometry::Axis::X {
        seg.from.y >= slot.top
            && seg.from.y <= sb
            && spans_overlap(span.start, span.end, slot.left, sr)
    } else {
        seg.from.x >= slot.left
            && seg.from.x <= sr
            && spans_overlap(span.start, span.end, slot.top, sb)
    }
}
fn route_overlaps_slot(
    route: &FlowchartEdgeRoute,
    b: &FlowchartSubgraphBounds,
    slot: &DiagramBounds,
    node_ids: &HashSet<String>,
) -> bool {
    if route.edge.from == b.id && !node_ids.contains(&b.id) {
        if let Some(first) = route.points.first() {
            let c =
                flowchart_source_connector(&FlowchartEndpointBounds::Subgraph(b.clone()), *first);
            if c.x >= slot.left
                && c.x < slot.left + slot.width
                && c.y >= slot.top
                && c.y < slot.top + slot.height
            {
                return true;
            }
        }
    }
    for i in 1..route.points.len() {
        if segment_overlaps_slot(route.points[i - 1], route.points[i], slot) {
            return true;
        }
    }
    let Some(rlb) = label_bounds(route) else {
        return false;
    };
    if !spans_overlap(
        rlb.top,
        rlb.top + rlb.height - 1,
        slot.top,
        slot.top + slot.height - 1,
    ) {
        return false;
    }
    spans_overlap(
        rlb.left,
        rlb.left + rlb.width - 1,
        slot.left,
        slot.left + slot.width - 1,
    )
}
fn choose_subgraph_label_side(
    b: &FlowchartSubgraphBounds,
    routes: &[FlowchartEdgeRoute],
    node_ids: &HashSet<String>,
) -> LabelSide {
    let top = label_slot(b, LabelSide::Top);
    if !routes
        .iter()
        .any(|r| route_overlaps_slot(r, b, &top, node_ids))
    {
        return LabelSide::Top;
    }
    let bot = label_slot(b, LabelSide::Bottom);
    if routes
        .iter()
        .any(|r| route_overlaps_slot(r, b, &bot, node_ids))
    {
        LabelSide::Top
    } else {
        LabelSide::Bottom
    }
}
fn path_bounds(p: &[FlowchartPoint]) -> Option<DiagramBounds> {
    diagram_bounds_from_points(p)
}
fn label_bounds(route: &FlowchartEdgeRoute) -> Option<DiagramBounds> {
    if route.edge.label.is_empty() {
        return None;
    }
    let l = flowchart_route_label_layout(route, visual_length);
    Some(DiagramBounds {
        left: l.point.x,
        top: l.point.y,
        width: l.width,
        height: l.height,
        center_x: l.point.x + l.width / 2,
        center_y: l.point.y + l.height / 2,
    })
}
fn subgraph_route_bounds(
    ids: &HashSet<String>,
    routes: &[FlowchartEdgeRoute],
) -> Vec<DiagramBounds> {
    let f: Vec<FlowchartEdgeRoute> = routes
        .iter()
        .filter(|r| ids.contains(&r.edge.from) && ids.contains(&r.edge.to))
        .cloned()
        .collect();
    route_render_bounds(&f)
}
fn route_render_bounds(routes: &[FlowchartEdgeRoute]) -> Vec<DiagramBounds> {
    let mut out = Vec::new();
    for r in routes {
        if let Some(b) = path_bounds(&r.points) {
            out.push(b);
        }
        if let Some(b) = label_bounds(r) {
            out.push(b);
        }
    }
    out
}

fn layout_ranked_nodes(
    diagram: &FlowchartDiagram,
    direction: FlowchartDirection,
    sizes: &OrderedMap<String, FlowchartNodeSize>,
    min_node_gap: i32,
    req_gap: i32,
    target_width: Option<i32>,
) -> (OrderedMap<String, FlowchartNodeBounds>, bool) {
    let horizontal = is_horizontal_direction(direction);
    let ranks = rank_nodes(diagram);
    let max_rank = ranks.values().copied().max().unwrap_or(0).max(0);
    let mut by_index: OrderedMap<i32, Vec<FlowchartNode>> = OrderedMap::default();
    let mut nr: OrderedMap<String, i32> = OrderedMap::default();
    for n in &diagram.nodes {
        let rank = ranks.get(&n.id).copied().unwrap_or(0);
        let norm = if direction == FlowchartDirection::Rl || direction == FlowchartDirection::Bt {
            max_rank - rank
        } else {
            rank
        };
        nr.insert(n.id.clone(), norm);
        by_index.entry(norm).or_default().push(n.clone());
    }
    reduce_rank_crossings(diagram, &ranks, &nr, &mut by_index);
    let spacious = min_node_gap.max(DEFAULT_MIN_BRANCH_LABEL_GAP);
    let widest_unlabeled = by_index
        .values()
        .map(|nodes| {
            nodes
                .iter()
                .map(|n| sizes.get(&n.id).map(|s| s.width).unwrap_or(0))
                .sum::<i32>()
                + (nodes.len().saturating_sub(1) as i32 * spacious).max(0)
        })
        .max()
        .unwrap_or(0)
        .max(0);
    let vertical_node_gap = |rank: i32| -> i32 {
        let widest = diagram
            .edges
            .iter()
            .filter(|e| {
                !e.label.is_empty()
                    && (nr.get(&e.from).copied() == Some(rank)
                        || nr.get(&e.to).copied() == Some(rank))
            })
            .map(|e| flowchart_label_width(&e.label, visual_length))
            .max()
            .unwrap_or(0)
            .max(0);
        if widest > 0 {
            spacious.max(flowchart_vertical_branch_label_gap(widest))
        } else if widest_unlabeled > DEFAULT_MAX_UNLABELED_RANK_WIDTH {
            min_node_gap
        } else {
            spacious
        }
    };
    let mut keys: Vec<i32> = by_index.keys().copied().collect();
    keys.sort();
    let hgaps = if horizontal {
        horizontal_rank_gaps(diagram, &nr, &keys, req_gap)
    } else {
        vec![]
    };
    let vgaps = if horizontal {
        vec![]
    } else {
        vertical_rank_gaps(diagram, &nr, &keys, req_gap)
    };
    let mut bounds: OrderedMap<String, FlowchartNodeBounds> = OrderedMap::default();
    let mut wrapped = false;
    if horizontal {
        let colw: Vec<i32> = keys
            .iter()
            .map(|k| {
                by_index
                    .get(k)
                    .unwrap()
                    .iter()
                    .map(|n| sizes.get(&n.id).unwrap().width)
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let colh: Vec<i32> = keys
            .iter()
            .map(|k| {
                let nodes = by_index.get(k).unwrap();
                nodes
                    .iter()
                    .map(|n| sizes.get(&n.id).unwrap().height)
                    .sum::<i32>()
                    + (nodes.len().saturating_sub(1) as i32 * min_node_gap).max(0)
            })
            .collect();
        let canvas_h = colh.iter().copied().max().unwrap_or(1).max(1);
        let baseline = canvas_h / 2;
        let mut x = 0i32;
        for ri in 0..keys.len() {
            let nodes = by_index.get(&keys[ri]).unwrap().clone();
            let cw = colw[ri];
            let mut y = baseline - colh[ri] / 2;
            for n in &nodes {
                let sz = sizes.get(&n.id).unwrap().clone();
                let left = x + (cw - sz.width) / 2;
                bounds.insert(
                    n.id.clone(),
                    FlowchartNodeBounds {
                        id: n.id.clone(),
                        width: sz.width,
                        height: sz.height,
                        lines: sz.lines.clone(),
                        left,
                        top: y,
                        center_x: left + sz.width / 2,
                        center_y: y + sz.height / 2,
                    },
                );
                y += sz.height + min_node_gap;
            }
            x += cw + hgaps.get(ri).copied().unwrap_or(0);
        }
    } else {
        struct Band {
            nodes: Vec<FlowchartNode>,
            width: i32,
            height: i32,
        }
        let mut rank_bands: Vec<(Vec<Band>, i32)> = Vec::new();
        for rank in &keys {
            let nodes = by_index.get(rank).unwrap().clone();
            let roomy = vertical_node_gap(*rank);
            let natural: i32 = nodes
                .iter()
                .map(|n| sizes.get(&n.id).unwrap().width)
                .sum::<i32>()
                + (nodes.len().saturating_sub(1) as i32 * roomy).max(0);
            let labeled: Vec<&FlowchartEdge> = diagram
                .edges
                .iter()
                .filter(|e| {
                    !e.label.is_empty()
                        && (nr.get(&e.from).copied() == Some(*rank)
                            || nr.get(&e.to).copied() == Some(*rank))
                })
                .collect();
            let needs_lanes = labeled.len() > 1
                && labeled.iter().any(|e| {
                    let targets: HashSet<String> = labeled
                        .iter()
                        .filter(|c| c.from == e.from)
                        .map(|c| c.to.clone())
                        .collect();
                    let sources: HashSet<String> = labeled
                        .iter()
                        .filter(|c| c.to == e.to)
                        .map(|c| c.from.clone())
                        .collect();
                    let grouped = |ids: &[String]| {
                        diagram.subgraphs.is_empty()
                            || diagram
                                .subgraphs
                                .iter()
                                .any(|sg| ids.iter().all(|id| sg.node_ids.iter().any(|n| n == id)))
                    };
                    let mut wf = vec![e.from.clone()];
                    wf.extend(targets.iter().cloned());
                    let mut wt = vec![e.to.clone()];
                    wt.extend(sources.iter().cloned());
                    (targets.len() > 1 && grouped(&wf)) || (sources.len() > 1 && grouped(&wt))
                });
            let node_gap = if let Some(tw) = target_width
                && natural > tw
                && (!needs_lanes || diagram.subgraphs.is_empty())
            {
                min_node_gap
            } else {
                roomy
            };
            let mut bands: Vec<Band> = Vec::new();
            for n in &nodes {
                let sz = sizes.get(&n.id).unwrap().clone();
                let cur_w = bands.last().map(|b| b.width + node_gap + sz.width);
                if bands.last().is_some()
                    && let Some(tw) = target_width
                    && cur_w.unwrap_or(0) > tw
                {
                    wrapped = true;
                    bands.push(Band {
                        nodes: vec![n.clone()],
                        width: sz.width,
                        height: sz.height,
                    });
                    continue;
                }
                match bands.last_mut() {
                    None => bands.push(Band {
                        nodes: vec![n.clone()],
                        width: sz.width,
                        height: sz.height,
                    }),
                    Some(c) => {
                        c.nodes.push(n.clone());
                        c.width = cur_w.unwrap_or(sz.width);
                        c.height = c.height.max(sz.height);
                    }
                }
            }
            rank_bands.push((bands, node_gap));
        }
        let canvas_w = rank_bands
            .iter()
            .flat_map(|(bs, _)| bs.iter().map(|b| b.width))
            .max()
            .unwrap_or(1)
            .max(1);
        let mut y = 0i32;
        for ri in 0..keys.len() {
            let (bands, node_gap) = &rank_bands[ri];
            for (bi, band) in bands.iter().enumerate() {
                let mut x = (canvas_w - band.width) / 2;
                for n in &band.nodes {
                    let sz = sizes.get(&n.id).unwrap().clone();
                    let top = y + (band.height - sz.height) / 2;
                    bounds.insert(
                        n.id.clone(),
                        FlowchartNodeBounds {
                            id: n.id.clone(),
                            width: sz.width,
                            height: sz.height,
                            lines: sz.lines.clone(),
                            left: x,
                            top,
                            center_x: x + sz.width / 2,
                            center_y: top + sz.height / 2,
                        },
                    );
                    x += sz.width + node_gap;
                }
                y += band.height
                    + if bi + 1 < bands.len() {
                        min_node_gap
                    } else {
                        0
                    };
            }
            y += vgaps.get(ri).copied().unwrap_or(0);
        }
    }
    (bounds, wrapped)
}

const CROSSING_SWEEPS: usize = 8;
#[derive(Clone, Debug)]
struct RankLink {
    layer: usize,
    upper: String,
    lower: String,
}
fn reduce_rank_crossings(
    diagram: &FlowchartDiagram,
    ranks: &OrderedMap<String, i32>,
    nr: &OrderedMap<String, i32>,
    by_index: &mut OrderedMap<i32, Vec<FlowchartNode>>,
) {
    if !diagram.subgraphs.is_empty() {
        return;
    }
    let mut keys: Vec<i32> = by_index.keys().copied().collect();
    keys.sort();
    let layer_of: HashMap<i32, usize> = keys.iter().enumerate().map(|(i, r)| (*r, i)).collect();
    let mut links: Vec<RankLink> = Vec::new();
    for e in &diagram.edges {
        let (Some(fr), Some(tr)) = (ranks.get(&e.from), ranks.get(&e.to)) else {
            continue;
        };
        if e.order_only || *tr != *fr + 1 {
            continue;
        }
        let (Some(&f), Some(&t)) = (nr.get(&e.from), nr.get(&e.to)) else {
            continue;
        };
        if (f - t).abs() != 1 {
            continue;
        }
        if f < t {
            links.push(RankLink {
                layer: layer_of[&f],
                upper: e.from.clone(),
                lower: e.to.clone(),
            });
        } else {
            links.push(RankLink {
                layer: layer_of[&t],
                upper: e.to.clone(),
                lower: e.from.clone(),
            });
        }
    }
    let original: Vec<Vec<String>> = keys
        .iter()
        .map(|k| {
            by_index
                .get(k)
                .unwrap()
                .iter()
                .map(|n| n.id.clone())
                .collect()
        })
        .collect();
    let initial = layer_crossings(&original, &links);
    if initial == 0 {
        return;
    }
    let mut current = original.clone();
    let mut best = original.clone();
    let mut best_c = initial;
    for sweep in 0..CROSSING_SWEEPS {
        current = sweep_layers(&current, &links, sweep % 2 == 0);
        let c = layer_crossings(&current, &links);
        if c < best_c {
            best = current.clone();
            best_c = c;
        }
    }
    if best == original {
        return;
    }
    let by_id: HashMap<String, FlowchartNode> = diagram
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.clone()))
        .collect();
    for (i, k) in keys.iter().enumerate() {
        by_index.insert(
            *k,
            best[i]
                .iter()
                .filter_map(|id| by_id.get(id).cloned())
                .collect(),
        );
    }
}
fn sweep_layers(layers: &[Vec<String>], links: &[RankLink], down: bool) -> Vec<Vec<String>> {
    let mut next: Vec<Vec<String>> = layers.to_vec();
    let order: Vec<usize> = if down {
        (1..next.len()).collect()
    } else {
        let mut v: Vec<usize> = (0..next.len().saturating_sub(1)).collect();
        v.reverse();
        v
    };
    for index in order {
        let fixed_idx = if down { index - 1 } else { index + 1 };
        let fixed = next[fixed_idx].clone();
        let fpos = |id: &str| {
            fixed
                .iter()
                .position(|c| c == id)
                .map(|p| p as i32)
                .unwrap_or(-1)
        };
        let mut keys: HashMap<String, f64> = HashMap::new();
        for (pos, id) in next[index].iter().enumerate() {
            let neigh: Vec<i32> = links
                .iter()
                .filter_map(|l| {
                    if down && l.layer == index - 1 && l.lower == *id {
                        Some(fpos(&l.upper))
                    } else if !down && l.layer == index && l.upper == *id {
                        Some(fpos(&l.lower))
                    } else {
                        None
                    }
                })
                .collect();
            let k = if neigh.is_empty() {
                pos as f64
            } else {
                neigh.iter().sum::<i32>() as f64 / neigh.len() as f64
            };
            keys.insert(id.clone(), k);
        }
        next[index].sort_by(|a, b| {
            keys.get(a)
                .copied()
                .unwrap_or(0.0)
                .partial_cmp(&keys.get(b).copied().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    next
}
fn layer_crossings(layers: &[Vec<String>], links: &[RankLink]) -> i32 {
    let mut pos: HashMap<String, i32> = HashMap::new();
    for layer in layers {
        for (i, id) in layer.iter().enumerate() {
            pos.insert(id.clone(), i as i32);
        }
    }
    let mut total = 0;
    for (i, l) in links.iter().enumerate() {
        for o in links.iter().skip(i + 1) {
            if o.layer == l.layer
                && (pos[&l.upper] - pos[&o.upper]) * (pos[&l.lower] - pos[&o.lower]) < 0
            {
                total += 1;
            }
        }
    }
    total
}

fn layout_local_subgraph_directions(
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
        let mut parent = subgraph.parent_id.as_ref().and_then(|p| sg_by_id.get(p));
        while let Some(cp) = parent
            && cp.direction.is_none()
        {
            parent = cp.parent_id.as_ref().and_then(|p| sg_by_id.get(p));
        }
        let direction = subgraph.direction.or_else(|| {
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
        });
        let Some(direction) = direction else { continue };
        if direction == diagram.direction {
            continue;
        }
        let children: Vec<FlowchartSubgraph> = sgs
            .iter()
            .filter(|c| c.parent_id.as_deref() == Some(subgraph.id.as_str()))
            .cloned()
            .collect();
        let covered: HashSet<String> = children
            .iter()
            .flat_map(|c| collect_subgraph_node_ids(diagram, &c.id))
            .collect();
        struct Item {
            id: String,
            node_ids: Vec<String>,
            bounds: DiagramBounds,
            child_id: Option<String>,
        }
        let mut items: Vec<Item> = Vec::new();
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
                items.push(Item {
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
                items.push(Item {
                    id: nid.clone(),
                    node_ids: vec![nid.clone()],
                    bounds: b.rect(),
                    child_id: None,
                });
            }
        }
        if items.is_empty() {
            continue;
        }
        let Some(cur) = bounds_from_children(&items.iter().map(|i| i.bounds).collect::<Vec<_>>())
        else {
            continue;
        };
        let mut by_ep: HashMap<String, String> = HashMap::new();
        for item in &items {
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
                shape: super::types::FlowchartNodeShape::Box,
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
        let mut group_offset = Point { x: 0, y: 0 };
        if target_width.is_some() {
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
            if overlaps(group_offset) {
                let vertical = !is_horizontal_direction(diagram.direction);
                let sign = if diagram.direction == FlowchartDirection::Rl
                    || diagram.direction == FlowchartDirection::Bt
                {
                    -1
                } else {
                    1
                };
                let mut found = false;
                'search: for dist in 1..1000 {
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
                        if overlaps(c) {
                            continue;
                        }
                        group_offset = c;
                        found = true;
                        break 'search;
                    }
                }
                if !found {
                    return Err(format!(
                        "Subgraph {} has no collision-free responsive position",
                        subgraph.id
                    ));
                }
            }
        }
        for (nid, t) in &translations {
            if let Some(b) = node_bounds.get_mut(nid) {
                node_bounds_translate(b, t.x + group_offset.x, t.y + group_offset.y);
            }
        }
    }
    Ok(wrapped)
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
fn subgraph_contains_endpoint(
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
fn edge_direction(diagram: &FlowchartDiagram, e: &FlowchartEdge) -> FlowchartDirection {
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
fn collect_subgraph_node_ids(diagram: &FlowchartDiagram, sgid: &str) -> Vec<String> {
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

fn rank_graph_components(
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
        for ci in 0..items.len() {
            if ci != tidx && pstart(&top_bounds(&items[ci], nb, sb)) < to_start {
                continue;
            }
            if ci == fidx {
                continue;
            }
            let it = items[ci].clone();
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
fn separate_top_level_items(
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
        for ii in 0..items.len() {
            let ib = top_bounds(&items[ii], nb, sb);
            let (start, size) = (
                if horizontal { ib.left } else { ib.top },
                if horizontal { ib.width } else { ib.height },
            );
            let Some(cur) = cursor else {
                cursor = Some(start + size);
                prev_id = Some(items[ii].id.clone());
                continue;
            };
            let pair = prev_id
                .as_deref()
                .map(|p| {
                    min_sg_edge_gap(diagram, p, &items[ii].id, &by_ep, gap, horizontal).max(
                        min_sg_edge_gap(diagram, &items[ii].id, p, &by_ep, gap, horizontal),
                    )
                })
                .unwrap_or(gap);
            let shift = cur + pair - start;
            moved = moved || shift != 0;
            let it = items[ii].clone();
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
            prev_id = Some(items[ii].id.clone());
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
                        lb.left <= rb.left + rb.width - 1
                            && lb.left + lb.width - 1 >= rb.left
                            && lb.top <= rb.top + rb.height - 1
                            && lb.top + lb.height - 1 >= rb.top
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

fn layout_subgraphs(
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

fn run_route(
    target: &FlowchartDiagram,
    bounds: &OrderedMap<String, FlowchartNodeBounds>,
    dir_diagram: &FlowchartDiagram,
    frames: Option<&OrderedMap<String, FlowchartSubgraphBounds>>,
    tw: Option<i32>,
    aligned: bool,
    locked: Option<&OrderedMap<usize, FlowchartEdgeRoute>>,
) -> Vec<FlowchartEdgeRoute> {
    route_flowchart_edges(
        target,
        bounds,
        &|e| edge_direction(dir_diagram, e),
        frames,
        tw,
        aligned,
        locked,
    )
}

fn layout_flowchart_with_direction(
    src: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
    direction: FlowchartDirection,
    responsive_fallback: bool,
) -> Result<FlowchartLayout, String> {
    let mut diagram = src.clone();
    diagram.direction = direction;
    let horizontal = is_horizontal_direction(direction);
    let min_node_gap = normalize_positive_int(options.min_node_gap, DEFAULT_MIN_NODE_GAP);
    let req_gap = normalize_positive_int(
        options.min_rank_gap,
        if options.compact {
            if horizontal {
                COMPACT_MIN_RANK_GAP
            } else {
                COMPACT_MIN_VERTICAL_RANK_GAP
            }
        } else if horizontal {
            DEFAULT_MIN_RANK_GAP
        } else {
            DEFAULT_MIN_VERTICAL_RANK_GAP
        },
    );
    let sizes: OrderedMap<String, FlowchartNodeSize> = diagram
        .nodes
        .iter()
        .map(|n| (n.id.clone(), node_size(n)))
        .collect();
    let target_width: Option<i32> = if !horizontal {
        options.layout_max_width.map(|v| v.max(1))
    } else {
        None
    };
    let (mut bounds, ranked_wrapped) = layout_ranked_nodes(
        &diagram,
        direction,
        &sizes,
        min_node_gap,
        req_gap,
        target_width,
    );
    let responsive = layout_local_subgraph_directions(
        &diagram,
        &mut bounds,
        min_node_gap,
        req_gap,
        target_width,
    )?;
    let aligned = responsive_fallback || responsive || ranked_wrapped;
    let node_ids = diagram.node_ids();
    let has_sg_eps = diagram
        .edges
        .iter()
        .any(|e| !e.order_only && (!node_ids.contains(&e.from) || !node_ids.contains(&e.to)));
    let member_diagram = if has_sg_eps {
        let mut m = diagram.clone();
        m.edges
            .retain(|e| node_ids.contains(&e.from) && node_ids.contains(&e.to));
        m
    } else {
        diagram.clone()
    };
    let half_gap = (req_gap / 2).max(1);
    let mut sb: OrderedMap<String, FlowchartSubgraphBounds> = OrderedMap::default();
    let mut routes: Vec<FlowchartEdgeRoute>;
    if diagram.subgraphs.is_empty() {
        routes = run_route(
            &diagram,
            &bounds,
            &diagram,
            None,
            target_width,
            aligned,
            None,
        );
    } else {
        routes = run_route(
            &member_diagram,
            &bounds,
            &diagram,
            None,
            target_width,
            aligned,
            None,
        );
        sb = layout_subgraphs(&diagram, &bounds, &routes);
        let moved =
            separate_top_level_items(&diagram, &mut bounds, &mut sb, half_gap, target_width);
        if moved {
            routes = run_route(
                &member_diagram,
                &bounds,
                &diagram,
                None,
                target_width,
                aligned,
                None,
            );
            sb = layout_subgraphs(&diagram, &bounds, &routes);
        }
        routes = run_route(
            &member_diagram,
            &bounds,
            &diagram,
            Some(&sb),
            target_width,
            aligned,
            None,
        );
        sb = layout_subgraphs(&diagram, &bounds, &routes);
        let expanded =
            separate_top_level_items(&diagram, &mut bounds, &mut sb, half_gap, target_width);
        if expanded {
            routes = run_route(
                &member_diagram,
                &bounds,
                &diagram,
                Some(&sb),
                target_width,
                aligned,
                None,
            );
        }
        if has_sg_eps {
            let locked: OrderedMap<usize, FlowchartEdgeRoute> =
                routes.iter().map(|r| (r.edge.id, r.clone())).collect();
            for e in diagram.edges.clone() {
                if e.order_only || node_ids.contains(&e.from) {
                    continue;
                }
                let Some(sf) = sb.get(&e.from).cloned() else {
                    continue;
                };
                let Some(tb) = bounds
                    .get(&e.to)
                    .map(|b| b.rect())
                    .or_else(|| sb.get(&e.to).map(|b| b.rect()))
                else {
                    continue;
                };
                if sf.label_side != LabelSide::Top {
                    continue;
                }
                if !is_horizontal_direction(edge_direction(&diagram, &e))
                    && tb.center_y < sf.center_y
                {
                    let bot = label_slot(&sf, LabelSide::Bottom);
                    if !routes
                        .iter()
                        .any(|r| route_overlaps_slot(r, &sf, &bot, &node_ids))
                    {
                        if let Some(f) = sb.get_mut(&e.from) {
                            f.label_side = LabelSide::Bottom;
                        }
                    }
                }
            }
            routes = run_route(
                &diagram,
                &bounds,
                &diagram,
                Some(&sb),
                target_width,
                aligned,
                Some(&locked),
            );
            let mut changes: Vec<(String, LabelSide)> = Vec::new();
            for (id, b) in sb.iter() {
                let ns = choose_subgraph_label_side(b, &routes, &node_ids);
                if ns != b.label_side {
                    changes.push((id.clone(), ns));
                }
            }
            let changed = !changes.is_empty();
            for (id, side) in changes {
                if let Some(b) = sb.get_mut(&id) {
                    b.label_side = side;
                }
            }
            if changed {
                routes = run_route(
                    &diagram,
                    &bounds,
                    &diagram,
                    Some(&sb),
                    target_width,
                    aligned,
                    Some(&locked),
                );
            }
        }
        avoid_flowchart_frame_borders(&mut routes, &bounds, &sb);
    }
    freeze_route_label_points(&mut routes);
    let mut all: Vec<DiagramBounds> = bounds.values().map(|b| b.rect()).collect();
    all.extend(sb.values().map(|b| b.rect()));
    all.extend(route_render_bounds(&routes));
    let min_l = all.iter().map(|b| b.left).min().unwrap_or(0).min(0);
    let min_t = all.iter().map(|b| b.top).min().unwrap_or(0).min(0);
    let (dx, dy) = ((-min_l).max(0), (-min_t).max(0));
    if dx > 0 || dy > 0 {
        for b in bounds.values_mut() {
            node_bounds_translate(b, dx, dy);
        }
        for b in sb.values_mut() {
            b.translate(dx, dy);
        }
        translate_routes(&mut routes, dx, dy);
    }
    let mut shifted: Vec<DiagramBounds> = bounds.values().map(|b| b.rect()).collect();
    shifted.extend(sb.values().map(|b| b.rect()));
    shifted.extend(route_render_bounds(&routes));
    let max_x = shifted
        .iter()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0);
    let max_y = shifted
        .iter()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    Ok(FlowchartLayout {
        diagram,
        bounds,
        routes,
        subgraph_bounds: sb,
        width: max_x + 4,
        height: max_y + 4,
    })
}

pub fn layout_flowchart_diagram(
    src: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
) -> Result<FlowchartLayout, String> {
    let direction = options.direction.unwrap_or(src.direction);
    let layout = layout_flowchart_with_direction(src, options, direction, false)?;
    let Some(mw) = options.layout_max_width else {
        return Ok(layout);
    };
    if !is_horizontal_direction(direction) || layout.width <= mw.max(1) {
        return Ok(layout);
    }
    layout_flowchart_with_direction(
        src,
        options,
        if direction == FlowchartDirection::Rl {
            FlowchartDirection::Bt
        } else {
            FlowchartDirection::Td
        },
        true,
    )
}

pub fn _unused_point(_p: Point) -> Point {
    point(_p.x, _p.y)
}
