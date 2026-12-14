//! Fan-in/fan-out lanes, edge record grouping, and routing for fans, parallel edges, and subgraph entries/exits.

use super::paths::{
    endpoint_side_point, is_vertical_direction, label_height, parallel_edge_path,
    parallel_lane_axis, right_render_extent, self_edge_path, vertical_travel,
};
use super::{
    BUS_CLEARANCE, EdgeRecord, EndpointsMap, NODE_CLEARANCE, PortRole, ROUTING_CANDIDATE_BUDGET,
};
use crate::merman::core::geometry::{
    Axis, Direction, Lane, Point, Side, advance_coordinate, after_farthest_coordinate,
    before_nearest_coordinate, bounds_side_point_outside, center_coordinate, coordinate,
    keep_after, keep_before, lane, opposite_side, path_through, path_via_lane, shift_point,
    side_for_direction,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute,
    FlowchartEndpointBounds, FlowchartPoint, FlowchartSubgraph, FlowchartSubgraphBounds,
};
use std::collections::{HashMap, HashSet};

fn source_fan_out_lane(
    sp: FlowchartPoint,
    tps: &[FlowchartPoint],
    axis: Axis,
    travel: Direction,
) -> i32 {
    let sc = coordinate(sp, axis);
    let unclamped = keep_before(
        advance_coordinate(coordinate(sp, axis), travel, BUS_CLEARANCE),
        before_nearest_coordinate(tps, axis, travel, NODE_CLEARANCE),
        travel,
    );
    keep_after(unclamped, sc, travel)
}
fn reserve_fan_out_lane(
    sp: FlowchartPoint,
    tps: &[FlowchartPoint],
    axis: Axis,
    travel: Direction,
    reserved: &mut HashSet<i32>,
) -> i32 {
    let preferred = source_fan_out_lane(sp, tps, axis, travel);
    let boundary = before_nearest_coordinate(tps, axis, travel, NODE_CLEARANCE);
    let source = coordinate(sp, axis);
    let mut checked = 0i32;
    let mut avail: Option<i32> = None;
    let mut offset = 0i32;
    while offset <= (boundary - preferred).abs() && checked < ROUTING_CANDIDATE_BUDGET {
        checked += 1;
        let c = advance_coordinate(preferred, travel, offset);
        if keep_before(c, boundary, travel) == c
            && keep_after(c, source, travel) == c
            && !reserved.contains(&c)
        {
            avail = Some(c);
            break;
        }
        offset += 1;
    }
    if avail.is_none() {
        let mut offset = 1i32;
        while offset <= (preferred - source).abs() && checked < ROUTING_CANDIDATE_BUDGET {
            checked += 1;
            let c = advance_coordinate(preferred, travel, -offset);
            if keep_before(c, boundary, travel) == c
                && keep_after(c, source, travel) == c
                && !reserved.contains(&c)
            {
                avail = Some(c);
                break;
            }
            offset += 1;
        }
    }
    let lane = avail.unwrap_or(preferred);
    reserved.insert(lane);
    lane
}
fn target_fan_in_lane(
    sps: &[FlowchartPoint],
    tp: FlowchartPoint,
    axis: Axis,
    travel: Direction,
) -> i32 {
    let tc = coordinate(tp, axis);
    let unclamped = keep_after(
        advance_coordinate(coordinate(tp, axis), travel, -BUS_CLEARANCE),
        after_farthest_coordinate(sps, axis, travel, NODE_CLEARANCE),
        travel,
    );
    keep_before(unclamped, advance_coordinate(tc, travel, -1), travel)
}
fn port_for_travel(
    b: &FlowchartEndpointBounds,
    travel: Direction,
    role: PortRole,
) -> FlowchartPoint {
    let side = if role == PortRole::Source {
        side_for_direction(travel)
    } else {
        opposite_side(side_for_direction(travel))
    };
    endpoint_side_point(b, side, role)
}
pub(super) fn subgraph_contains_member(
    sgs: &[FlowchartSubgraph],
    sg: &FlowchartSubgraph,
    id: &str,
) -> bool {
    sg.node_ids.iter().any(|n| n == id)
        || sgs.iter().any(|c| {
            c.parent_id.as_deref() == Some(sg.id.as_str())
                && (c.id == id || subgraph_contains_member(sgs, c, id))
        })
}
pub(super) fn horizontal_forward_records(
    edges: &[FlowchartEdge],
    eps: &EndpointsMap,
    d: FlowchartDirection,
) -> Vec<EdgeRecord> {
    let travel = if d == FlowchartDirection::Rl {
        Direction::Left
    } else {
        Direction::Right
    };
    let mut out = Vec::new();
    for e in edges {
        let (Some(s), Some(t)) = (eps.get(&e.from), eps.get(&e.to)) else {
            continue;
        };
        let fwd = if d == FlowchartDirection::Rl {
            center_coordinate(t, Axis::X) < center_coordinate(s, Axis::X)
        } else {
            center_coordinate(t, Axis::X) > center_coordinate(s, Axis::X)
        };
        if !fwd {
            continue;
        }
        out.push(EdgeRecord {
            edge: e.clone(),
            source_port: port_for_travel(s, travel, PortRole::Source),
            target_port: port_for_travel(t, travel, PortRole::Target),
        });
    }
    out
}
pub(super) fn vertical_forward_records(
    edges: &[FlowchartEdge],
    eps: &EndpointsMap,
    d: FlowchartDirection,
) -> Vec<EdgeRecord> {
    let travel = if d == FlowchartDirection::Bt {
        Direction::Up
    } else {
        Direction::Down
    };
    let mut out = Vec::new();
    for e in edges {
        let (Some(s), Some(t)) = (eps.get(&e.from), eps.get(&e.to)) else {
            continue;
        };
        let fwd = if d == FlowchartDirection::Bt {
            center_coordinate(t, Axis::Y) < center_coordinate(s, Axis::Y)
        } else {
            center_coordinate(t, Axis::Y) > center_coordinate(s, Axis::Y)
        };
        if !fwd {
            continue;
        }
        out.push(EdgeRecord {
            edge: e.clone(),
            source_port: port_for_travel(s, travel, PortRole::Source),
            target_port: port_for_travel(t, travel, PortRole::Target),
        });
    }
    out
}
fn horizontal_exit_subgraph<'a>(
    d: &'a FlowchartDiagram,
    e: &FlowchartEdge,
) -> Option<&'a FlowchartSubgraph> {
    for sg in d.subgraphs.iter().rev() {
        if sg.direction != Some(FlowchartDirection::Lr)
            && sg.direction != Some(FlowchartDirection::Rl)
        {
            continue;
        }
        if sg.id == e.from || sg.id == e.to {
            continue;
        }
        if subgraph_contains_member(&d.subgraphs, sg, &e.from)
            && !subgraph_contains_member(&d.subgraphs, sg, &e.to)
        {
            return Some(sg);
        }
    }
    None
}
fn horizontal_entry_subgraph<'a>(
    d: &'a FlowchartDiagram,
    e: &FlowchartEdge,
) -> Option<&'a FlowchartSubgraph> {
    for sg in d.subgraphs.iter().rev() {
        if sg.direction != Some(FlowchartDirection::Lr)
            && sg.direction != Some(FlowchartDirection::Rl)
        {
            continue;
        }
        if sg.id == e.from || sg.id == e.to {
            continue;
        }
        if subgraph_contains_member(&d.subgraphs, sg, &e.to)
            && !subgraph_contains_member(&d.subgraphs, sg, &e.from)
        {
            return Some(sg);
        }
    }
    None
}
fn horiz_entry_travel(sg: &FlowchartSubgraph) -> Direction {
    if sg.direction == Some(FlowchartDirection::Rl) {
        Direction::Left
    } else {
        Direction::Right
    }
}
fn horiz_entry_lane(sg: &FlowchartSubgraph, b: &FlowchartSubgraphBounds) -> i32 {
    if sg.direction == Some(FlowchartDirection::Rl) {
        b.left + b.width + BUS_CLEARANCE
    } else {
        b.left - BUS_CLEARANCE
    }
}
fn horiz_join_y(from: &FlowchartSubgraphBounds, tb: &FlowchartSubgraphBounds) -> i32 {
    if from.center_y <= tb.center_y {
        let s = from.top + from.height;
        let e = tb.top - 1;
        if s <= e { (s + e) / 2 } else { s }
    } else {
        let s = tb.top + tb.height;
        let e = from.top - 1;
        if s <= e { (s + e) / 2 } else { e }
    }
}
fn horiz_exit_join_y(from: &FlowchartSubgraphBounds, tp: FlowchartPoint, below: bool) -> i32 {
    if below {
        let o = from.top + from.height;
        let bt = tp.y - 1;
        let p = tp.y - BUS_CLEARANCE;
        if o <= bt { o.max(p).min(bt) } else { bt }
    } else {
        let o = from.top - 1;
        let at = tp.y + 1;
        let p = tp.y + BUS_CLEARANCE;
        if at <= o { o.min(p).max(at) } else { at }
    }
}
fn group_records<T: Clone>(
    recs: &[T],
    key: impl Fn(&T) -> String,
) -> indexmap::IndexMap<String, Vec<T>> {
    let mut g: indexmap::IndexMap<String, Vec<T>> = indexmap::IndexMap::new();
    for r in recs {
        g.entry(key(r)).or_default().push(r.clone());
    }
    g
}
fn fan_route(
    e: FlowchartEdge,
    sp: FlowchartPoint,
    tp: FlowchartPoint,
    l: Lane,
) -> FlowchartEdgeRoute {
    FlowchartEdgeRoute::new(e, path_via_lane(sp, l, tp))
}
fn align_clustered(recs: &[EdgeRecord]) -> Vec<EdgeRecord> {
    if recs.is_empty() {
        return vec![];
    }
    let xs: Vec<i32> = recs.iter().map(|r| r.source_port.x).collect();
    if *xs.iter().max().expect("recs is non-empty") - *xs.iter().min().expect("recs is non-empty")
        > 1
    {
        return recs.to_vec();
    }
    let x = ((xs.iter().sum::<i32>() as f64 / xs.len() as f64) + 0.5).floor() as i32;
    recs.iter()
        .map(|r| {
            let mut n = r.clone();
            n.source_port.x = x;
            n
        })
        .collect()
}
pub(super) fn route_horizontal_fan_out(
    recs: &[EdgeRecord],
    eps: &EndpointsMap,
    d: FlowchartDirection,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let mut reserved: HashSet<i32> = HashSet::new();
    let mut owners: HashMap<String, String> = HashMap::new();
    for (sid, srecs) in group_records(recs, |r| r.edge.from.clone()) {
        if srecs.len() < 2 {
            continue;
        }
        let travel = if d == FlowchartDirection::Rl {
            Direction::Left
        } else {
            Direction::Right
        };
        let sp = srecs[0].source_port;
        let tps: Vec<FlowchartPoint> = srecs.iter().map(|r| r.target_port).collect();
        let bus = reserve_fan_out_lane(sp, &tps, Axis::X, travel, &mut reserved);
        for rec in &srecs {
            let owner = owners.get(&rec.edge.to).cloned();
            owners
                .entry(rec.edge.to.clone())
                .or_insert_with(|| sid.clone());
            let target = eps.get(&rec.edge.to);
            if owner.is_none() || owner.as_deref() == Some(sid.as_str()) || target.is_none() {
                routes.push(fan_route(
                    rec.edge.clone(),
                    sp,
                    rec.target_port,
                    lane(Axis::X, bus),
                ));
                handled.insert(rec.edge.id);
                continue;
            }
            let target = target.expect("target is Some on this path");
            let tside = if sp.y < rec.target_port.y {
                Side::Top
            } else {
                Side::Bottom
            };
            let tp = endpoint_side_point(target, tside, PortRole::Target);
            let approach = shift_point(
                tp,
                if tside == Side::Top {
                    Direction::Up
                } else {
                    Direction::Down
                },
                1,
            );
            routes.push(FlowchartEdgeRoute::new(
                rec.edge.clone(),
                path_through(&[
                    sp,
                    Point { x: bus, y: sp.y },
                    Point {
                        x: bus,
                        y: approach.y,
                    },
                    approach,
                    tp,
                ]),
            ));
            handled.insert(rec.edge.id);
        }
    }
}
pub(super) fn route_horizontal_fan_in(
    recs: &[EdgeRecord],
    d: FlowchartDirection,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let unh: Vec<EdgeRecord> = recs
        .iter()
        .filter(|r| !handled.contains(&r.edge.id))
        .cloned()
        .collect();
    for (_to, trecs) in group_records(&unh, |r| r.edge.to.clone()) {
        if trecs.len() < 2 {
            continue;
        }
        let travel = if d == FlowchartDirection::Rl {
            Direction::Left
        } else {
            Direction::Right
        };
        let tp = trecs[0].target_port;
        let sps: Vec<FlowchartPoint> = trecs.iter().map(|r| r.source_port).collect();
        let bus = target_fan_in_lane(&sps, tp, Axis::X, travel);
        for rec in &trecs {
            routes.push(fan_route(
                rec.edge.clone(),
                rec.source_port,
                tp,
                lane(Axis::X, bus),
            ));
            handled.insert(rec.edge.id);
        }
    }
}
pub(super) fn route_vertical_fan_out(
    recs: &[EdgeRecord],
    d: FlowchartDirection,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    for (_f, srecs) in group_records(recs, |r| r.edge.from.clone()) {
        if srecs.len() < 2 {
            continue;
        }
        let travel = if d == FlowchartDirection::Bt {
            Direction::Up
        } else {
            Direction::Down
        };
        let sp = srecs[0].source_port;
        let tps: Vec<FlowchartPoint> = srecs.iter().map(|r| r.target_port).collect();
        let bus = source_fan_out_lane(sp, &tps, Axis::Y, travel);
        for rec in &srecs {
            routes.push(fan_route(
                rec.edge.clone(),
                sp,
                rec.target_port,
                lane(Axis::Y, bus),
            ));
            handled.insert(rec.edge.id);
        }
    }
}
pub(super) fn route_vertical_fan_in(
    recs: &[EdgeRecord],
    d: FlowchartDirection,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let unh: Vec<EdgeRecord> = recs
        .iter()
        .filter(|r| !handled.contains(&r.edge.id))
        .cloned()
        .collect();
    for (_to, unaligned) in group_records(&unh, |r| r.edge.to.clone()) {
        let trecs = align_clustered(&unaligned);
        if trecs.len() < 2 {
            continue;
        }
        let travel = if d == FlowchartDirection::Bt {
            Direction::Up
        } else {
            Direction::Down
        };
        let tp = trecs[0].target_port;
        let sps: Vec<FlowchartPoint> = trecs.iter().map(|r| r.source_port).collect();
        let bus = target_fan_in_lane(&sps, tp, Axis::Y, travel);
        for rec in &trecs {
            routes.push(fan_route(
                rec.edge.clone(),
                rec.source_port,
                tp,
                lane(Axis::Y, bus),
            ));
            handled.insert(rec.edge.id);
        }
    }
}
pub(super) fn route_parallel_edges(
    diagram: &FlowchartDiagram,
    eps: &EndpointsMap,
    dir_for: &dyn Fn(&FlowchartEdge) -> FlowchartDirection,
    aligned: bool,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    for (_k, edges) in group_records(&diagram.edges, |e| format!("{}:{}", e.from, e.to)) {
        if edges.len() < 2 {
            continue;
        }
        let (Some(from), Some(to)) = (eps.get(&edges[0].from), eps.get(&edges[0].to)) else {
            continue;
        };
        let (from, to) = (from.clone(), to.clone());
        if from.id() == to.id() {
            for (off, e) in edges.iter().enumerate() {
                routes.push(FlowchartEdgeRoute::new(
                    e.clone(),
                    self_edge_path(&from, off as i32),
                ));
                handled.insert(e.id);
            }
            continue;
        }
        let paxis = if aligned && is_vertical_direction(dir_for(&edges[0])) {
            Axis::X
        } else {
            parallel_lane_axis(&from, &to)
        };
        let mut prev: Option<FlowchartEdgeRoute> = None;
        for e in &edges {
            let h = label_height(e);
            let lc = if paxis == Axis::X {
                match &prev {
                    Some(p) => right_render_extent(p) + NODE_CLEARANCE,
                    None => {
                        let fr = from.rect();
                        let tr = to.rect();
                        bounds_side_point_outside(&fr, Side::Right)
                            .x
                            .max(bounds_side_point_outside(&tr, Side::Right).x)
                            + (if aligned { 1 } else { 0 })
                    }
                }
            } else {
                match &prev {
                    Some(p) => {
                        p.points.iter().map(|pt| pt.y).max().unwrap_or(0)
                            + (if h > 1 { h + 1 } else { 1 })
                    }
                    None => {
                        let fr = from.rect();
                        let tr = to.rect();
                        bounds_side_point_outside(&fr, Side::Bottom)
                            .y
                            .max(bounds_side_point_outside(&tr, Side::Bottom).y)
                            + (if h > 1 { h } else { 0 })
                    }
                }
            };
            let mut r =
                FlowchartEdgeRoute::new(e.clone(), parallel_edge_path(&from, &to, paxis, lc));
            r.label_axis = Some(if paxis == Axis::X { Axis::Y } else { Axis::X });
            routes.push(r.clone());
            handled.insert(e.id);
            prev = Some(r);
        }
    }
}
pub(super) fn route_horizontal_subgraph_exit_fan_in(
    diagram: &FlowchartDiagram,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let Some(sb) = sb else { return };
    let mut groups: indexmap::IndexMap<
        String,
        Vec<(FlowchartEdge, FlowchartSubgraph, FlowchartEndpointBounds)>,
    > = indexmap::IndexMap::new();
    for e in &diagram.edges {
        if handled.contains(&e.id) {
            continue;
        }
        let Some(sg) = horizontal_exit_subgraph(diagram, e) else {
            continue;
        };
        let (Some(src), Some(_)) = (eps.get(&e.from), eps.get(&e.to)) else {
            continue;
        };
        groups
            .entry(format!("{}:{}", sg.id, e.to))
            .or_default()
            .push((e.clone(), sg.clone(), src.clone()));
    }
    for (_k, group) in groups {
        let sg = group[0].1.clone();
        let Some(sgb) = sb.get(&sg.id) else { continue };
        let Some(target) = eps.get(&group[0].0.to) else {
            continue;
        };
        let travel = if sg.direction == Some(FlowchartDirection::Rl) {
            Direction::Left
        } else {
            Direction::Right
        };
        let bus = if sg.direction == Some(FlowchartDirection::Rl) {
            sgb.left - BUS_CLEARANCE
        } else {
            sgb.left + sgb.width + BUS_CLEARANCE
        };
        let tsg = horizontal_entry_subgraph(diagram, &group[0].0);
        let tsb = tsg.and_then(|s| sb.get(&s.id));
        let below = target.center_y() >= sgb.center_y;
        let tp = if let Some(s) = tsg {
            port_for_travel(target, horiz_entry_travel(s), PortRole::Target)
        } else {
            endpoint_side_point(
                target,
                if below { Side::Top } else { Side::Bottom },
                PortRole::Target,
            )
        };
        let join = if let Some(tb) = tsb {
            horiz_join_y(sgb, tb)
        } else {
            horiz_exit_join_y(sgb, tp, below)
        };
        let entry = if let (Some(s), Some(tb)) = (tsg, tsb) {
            horiz_entry_lane(s, tb)
        } else {
            tp.x
        };
        for (e, _s, src) in &group {
            let sp = port_for_travel(src, travel, PortRole::Source);
            routes.push(FlowchartEdgeRoute::new(
                e.clone(),
                path_through(&[
                    sp,
                    Point { x: bus, y: sp.y },
                    Point { x: bus, y: join },
                    Point { x: entry, y: join },
                    Point { x: entry, y: tp.y },
                    tp,
                ]),
            ));
            handled.insert(e.id);
        }
    }
}
pub(super) fn route_horizontal_subgraph_entries(
    diagram: &FlowchartDiagram,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let Some(sb) = sb else { return };
    for e in &diagram.edges {
        if handled.contains(&e.id) {
            continue;
        }
        let sg = horizontal_entry_subgraph(diagram, e);
        let sgb = sg.and_then(|s| sb.get(&s.id));
        let (Some(sg), Some(sgb), Some(from), Some(to)) =
            (sg, sgb, eps.get(&e.from), eps.get(&e.to))
        else {
            continue;
        };
        let tp = port_for_travel(to, horiz_entry_travel(sg), PortRole::Target);
        let entry = horiz_entry_lane(sg, sgb);
        let travel = vertical_travel(from, to);
        let sp = port_for_travel(from, travel, PortRole::Source);
        routes.push(FlowchartEdgeRoute::new(
            e.clone(),
            path_through(&[
                sp,
                Point { x: entry, y: sp.y },
                Point { x: entry, y: tp.y },
                tp,
            ]),
        ));
        handled.insert(e.id);
    }
}
