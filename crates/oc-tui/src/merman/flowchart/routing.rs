//! Port of upstream `flowchart/routing.ts`.
use super::labels::{
    FlowchartEdgeLabelLayout, flowchart_edge_label_layout, flowchart_route_label_layout,
};
use super::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute,
    FlowchartEndpointBounds, FlowchartNodeBounds, FlowchartPoint, FlowchartSubgraph,
    FlowchartSubgraphBounds, LabelSide,
};
use crate::merman::core::geometry::{
    Axis, DiagramBounds, Direction, Lane, Point, Side, advance_coordinate,
    after_farthest_coordinate, before_nearest_coordinate, bounds_center, bounds_side_point,
    bounds_side_point_outside, center_coordinate, coordinate, keep_after, keep_before, lane,
    opposite_side, orthogonal_path_points, orthogonal_path_with, path_through, path_via_lane,
    point, segment_between, segment_span, shift_point, side_for_direction, snap_coordinate,
    with_coordinate,
};
use crate::merman::core::text::{diagram_text_width, split_diagram_lines};
use std::collections::{HashMap, HashSet};

pub use crate::merman::core::geometry::direction_between as flowchart_direction_between;

const BUS_CLEARANCE: i32 = 3;
const NODE_CLEARANCE: i32 = 2;
const ROUTING_CANDIDATE_BUDGET: i32 = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PortRole {
    Source,
    Target,
}

#[derive(Clone, Debug)]
struct EdgeRecord {
    edge: FlowchartEdge,
    source_port: FlowchartPoint,
    target_port: FlowchartPoint,
}

pub type EndpointsMap = indexmap::IndexMap<String, FlowchartEndpointBounds>;

fn is_vertical_direction(d: FlowchartDirection) -> bool {
    matches!(
        d,
        FlowchartDirection::Tb | FlowchartDirection::Td | FlowchartDirection::Bt
    )
}
fn vertical_travel(from: &FlowchartEndpointBounds, to: &FlowchartEndpointBounds) -> Direction {
    if center_coordinate(to, Axis::Y) >= center_coordinate(from, Axis::Y) {
        Direction::Down
    } else {
        Direction::Up
    }
}
fn is_vertical_back_edge(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    d: FlowchartDirection,
) -> bool {
    if d == FlowchartDirection::Bt {
        center_coordinate(to, Axis::Y) > center_coordinate(from, Axis::Y)
    } else {
        center_coordinate(to, Axis::Y) < center_coordinate(from, Axis::Y)
    }
}
fn is_horizontal_back_edge(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    d: FlowchartDirection,
) -> bool {
    if d == FlowchartDirection::Rl {
        center_coordinate(to, Axis::X) > center_coordinate(from, Axis::X)
    } else {
        center_coordinate(to, Axis::X) < center_coordinate(from, Axis::X)
    }
}
fn horizontal_travel(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    d: FlowchartDirection,
) -> Direction {
    let tir = center_coordinate(to, Axis::X) > center_coordinate(from, Axis::X);
    let tisr = center_coordinate(to, Axis::X) >= center_coordinate(from, Axis::X);
    if d == FlowchartDirection::Rl {
        if tir {
            Direction::Right
        } else {
            Direction::Left
        }
    } else if tisr {
        Direction::Right
    } else {
        Direction::Left
    }
}

pub fn subgraph_title_bounds(b: &FlowchartSubgraphBounds) -> DiagramBounds {
    let lines = split_diagram_lines(&b.label);
    DiagramBounds {
        left: b.left + 2,
        top: if b.label_side == LabelSide::Top {
            b.top
        } else {
            b.top + b.height - lines.len() as i32
        },
        width: lines
            .iter()
            .map(|l| diagram_text_width(&format!(" {l} ")))
            .max()
            .unwrap_or(0),
        height: lines.len() as i32,
        center_x: 0,
        center_y: 0,
    }
}

fn clear_subgraph_title_port(
    bounds: &FlowchartEndpointBounds,
    port: FlowchartPoint,
    role: PortRole,
) -> FlowchartPoint {
    if role != PortRole::Source {
        return port;
    }
    let Some(sg) = bounds.subgraph() else {
        return port;
    };
    if sg.label.is_empty() {
        return port;
    }
    let connector = flowchart_source_connector(bounds, port);
    let title = subgraph_title_bounds(sg);
    let overlaps = connector.y >= title.top
        && connector.y < title.top + title.height
        && connector.x >= title.left
        && connector.x < title.left + title.width;
    if !overlaps {
        return port;
    }
    let after = title.left + title.width;
    if after <= sg.left + sg.width - 2 {
        return Point {
            x: after,
            y: port.y,
        };
    }
    if title.left - 1 >= sg.left + 1 {
        return Point {
            x: title.left - 1,
            y: port.y,
        };
    }
    port
}
fn endpoint_side_point(
    bounds: &FlowchartEndpointBounds,
    side: Side,
    role: PortRole,
) -> FlowchartPoint {
    let r = bounds.rect();
    clear_subgraph_title_port(bounds, bounds_side_point_outside(&r, side), role)
}
fn vertical_back_edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    left_boundary: Option<i32>,
) -> Vec<FlowchartPoint> {
    let start = endpoint_side_point(from, Side::Left, PortRole::Source);
    let end = endpoint_side_point(to, Side::Left, PortRole::Target);
    let bus = after_farthest_coordinate(&[start, end], Axis::X, Direction::Left, BUS_CLEARANCE)
        .min(match left_boundary {
            Some(b) => b - BUS_CLEARANCE * 2,
            None => i32::MAX,
        });
    path_via_lane(start, lane(Axis::X, bus), end)
}
fn vertical_forward_edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
) -> Vec<FlowchartPoint> {
    let travel = vertical_travel(from, to);
    let ss = side_for_direction(travel);
    let es = opposite_side(ss);
    let sc = bounds_center(&from.rect());
    let tc = bounds_center(&to.rect());
    let fr = from.rect();
    let snapped = with_coordinate(
        bounds_side_point_outside(&fr, ss),
        Axis::X,
        snap_coordinate(sc.x, tc.x, 1),
    );
    let start = clear_subgraph_title_port(from, snapped, PortRole::Source);
    let end = endpoint_side_point(to, es, PortRole::Target);
    orthogonal_path_with(start, end, Some(Axis::Y), None)
}
fn horizontal_back_edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
) -> Vec<FlowchartPoint> {
    let start = endpoint_side_point(from, Side::Top, PortRole::Source);
    let end = endpoint_side_point(to, Side::Top, PortRole::Target);
    let bus = after_farthest_coordinate(&[start, end], Axis::Y, Direction::Up, BUS_CLEARANCE);
    path_via_lane(start, lane(Axis::Y, bus), end)
}
fn horizontal_edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    d: FlowchartDirection,
) -> Vec<FlowchartPoint> {
    if from.left() < to.left() + to.width() && to.left() < from.left() + from.width() {
        return vertical_forward_edge_path(from, to);
    }
    if is_horizontal_back_edge(from, to, d) {
        return horizontal_back_edge_path(from, to);
    }
    let travel = horizontal_travel(from, to, d);
    let ss = side_for_direction(travel);
    orthogonal_path_with(
        endpoint_side_point(from, ss, PortRole::Source),
        endpoint_side_point(to, opposite_side(ss), PortRole::Target),
        Some(Axis::X),
        None,
    )
}
fn self_edge_path(b: &FlowchartEndpointBounds, off: i32) -> Vec<FlowchartPoint> {
    let start = endpoint_side_point(b, Side::Right, PortRole::Source);
    let end = endpoint_side_point(b, Side::Bottom, PortRole::Target);
    let rx = b.left() + b.width() + BUS_CLEARANCE + off;
    let by = b.top() + b.height() + 1 + off;
    vec![
        start,
        Point { x: rx, y: start.y },
        Point { x: rx, y: by },
        Point { x: end.x, y: by },
        end,
    ]
}
fn parallel_edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    axis: Axis,
    lc: i32,
) -> Vec<FlowchartPoint> {
    if axis == Axis::Y {
        let s = endpoint_side_point(from, Side::Bottom, PortRole::Source);
        let e = endpoint_side_point(to, Side::Bottom, PortRole::Target);
        return path_via_lane(s, lane(Axis::Y, lc), e);
    }
    let s = endpoint_side_point(from, Side::Right, PortRole::Source);
    let e = endpoint_side_point(to, Side::Right, PortRole::Target);
    path_via_lane(s, lane(Axis::X, lc), e)
}
fn label_height(e: &FlowchartEdge) -> i32 {
    if e.label.is_empty() {
        0
    } else {
        split_diagram_lines(&e.label).len() as i32
    }
}
fn right_render_extent(r: &FlowchartEdgeRoute) -> i32 {
    let mut right = r.points.iter().map(|p| p.x).max().unwrap_or(0);
    if !r.edge.label.is_empty() {
        let l = flowchart_route_label_layout(r, diagram_text_width);
        right = right.max(l.point.x + l.width - 1);
    }
    right
}
fn parallel_lane_axis(from: &FlowchartEndpointBounds, to: &FlowchartEndpointBounds) -> Axis {
    if (to.center_x() - from.center_x()).abs() >= (to.center_y() - from.center_y()).abs() {
        Axis::Y
    } else {
        Axis::X
    }
}
fn edge_path(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    d: FlowchartDirection,
    lb: Option<i32>,
) -> Vec<FlowchartPoint> {
    if from.id() == to.id() {
        return self_edge_path(from, 0);
    }
    if !is_vertical_direction(d) {
        return horizontal_edge_path(from, to, d);
    }
    if from.top() < to.top() + to.height() && to.top() < from.top() + from.height() {
        let travel = if center_coordinate(to, Axis::X) >= center_coordinate(from, Axis::X) {
            Direction::Right
        } else {
            Direction::Left
        };
        return orthogonal_path_with(
            endpoint_side_point(from, side_for_direction(travel), PortRole::Source),
            endpoint_side_point(
                to,
                opposite_side(side_for_direction(travel)),
                PortRole::Target,
            ),
            None,
            None,
        );
    }
    if is_vertical_back_edge(from, to, d) {
        vertical_back_edge_path(from, to, lb)
    } else {
        vertical_forward_edge_path(from, to)
    }
}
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
fn subgraph_contains_member(sgs: &[FlowchartSubgraph], sg: &FlowchartSubgraph, id: &str) -> bool {
    sg.node_ids.iter().any(|n| n == id)
        || sgs.iter().any(|c| {
            c.parent_id.as_deref() == Some(sg.id.as_str())
                && (c.id == id || subgraph_contains_member(sgs, c, id))
        })
}
fn horizontal_forward_records(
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
fn vertical_forward_records(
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
    if *xs.iter().max().unwrap() - *xs.iter().min().unwrap() > 1 {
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
fn route_horizontal_fan_out(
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
            let target = target.unwrap();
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
fn route_horizontal_fan_in(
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
fn route_vertical_fan_out(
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
fn route_vertical_fan_in(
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
fn route_parallel_edges(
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
            let mut off = 0;
            for e in &edges {
                routes.push(FlowchartEdgeRoute::new(
                    e.clone(),
                    self_edge_path(&from, off),
                ));
                handled.insert(e.id);
                off += 1;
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
fn route_horizontal_subgraph_exit_fan_in(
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
fn route_horizontal_subgraph_entries(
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AllowedContact {
    Source,
    Target,
    Both,
}

fn path_intersects_bounds(
    points: &[FlowchartPoint],
    b: &DiagramBounds,
    allowed: Option<AllowedContact>,
) -> bool {
    let right = b.left + b.width - 1;
    let bottom = b.top + b.height - 1;
    for i in 1..points.len() {
        let (from, to) = (points[i - 1], points[i]);
        if from.x == to.x {
            if from.x < b.left || from.x > right {
                continue;
            }
            let ot = from.y.min(to.y).max(b.top);
            let ob = from.y.max(to.y).min(bottom);
            if ot > ob {
                continue;
            }
            let sc = matches!(
                allowed,
                Some(AllowedContact::Source) | Some(AllowedContact::Both)
            ) && i == 1
                && ot == ob
                && from.x == points[0].x
                && ot == points[0].y;
            let tc = matches!(
                allowed,
                Some(AllowedContact::Target) | Some(AllowedContact::Both)
            ) && i == points.len() - 1
                && ot == ob
                && to.x == points[points.len() - 1].x
                && ot == points[points.len() - 1].y;
            if !sc && !tc {
                return true;
            }
            continue;
        }
        if from.y < b.top || from.y > bottom {
            continue;
        }
        let ol = from.x.min(to.x).max(b.left);
        let orr = from.x.max(to.x).min(right);
        if ol > orr {
            continue;
        }
        let sc = matches!(
            allowed,
            Some(AllowedContact::Source) | Some(AllowedContact::Both)
        ) && i == 1
            && ol == orr
            && ol == points[0].x
            && from.y == points[0].y;
        let tc = matches!(
            allowed,
            Some(AllowedContact::Target) | Some(AllowedContact::Both)
        ) && i == points.len() - 1
            && ol == orr
            && ol == points[points.len() - 1].x
            && to.y == points[points.len() - 1].y;
        if !sc && !tc {
            return true;
        }
    }
    false
}
fn rect_of(l: i32, t: i32, w: i32, h: i32) -> DiagramBounds {
    DiagramBounds {
        left: l,
        top: t,
        width: w,
        height: h,
        center_x: 0,
        center_y: 0,
    }
}
fn label_intersects_bounds(label: Option<&FlowchartEdgeLabelLayout>, b: &DiagramBounds) -> bool {
    let Some(l) = label else { return false };
    l.point.x <= b.left + b.width - 1
        && l.point.x + l.width - 1 >= b.left
        && l.point.y <= b.top + b.height - 1
        && l.point.y + l.height - 1 >= b.top
}
fn label_intersects_frame(
    label: Option<&FlowchartEdgeLabelLayout>,
    b: &FlowchartSubgraphBounds,
) -> bool {
    let Some(l) = label else { return false };
    let lr = l.point.x + l.width - 1;
    let lb = l.point.y + l.height - 1;
    let right = b.left + b.width - 1;
    let bottom = b.top + b.height - 1;
    (l.point.x <= right
        && lr >= b.left
        && ((l.point.y <= b.top && lb >= b.top) || (l.point.y <= bottom && lb >= bottom)))
        || (l.point.y <= bottom
            && lb >= b.top
            && ((l.point.x <= b.left && lr >= b.left) || (l.point.x <= right && lr >= right)))
}
fn route_length(r: &FlowchartEdgeRoute) -> i32 {
    (1..r.points.len())
        .map(|i| {
            (r.points[i].x - r.points[i - 1].x).abs() + (r.points[i].y - r.points[i - 1].y).abs()
        })
        .sum()
}
fn label_intersects_labels(
    label: Option<&FlowchartEdgeLabelLayout>,
    others: &[FlowchartEdgeLabelLayout],
) -> bool {
    let Some(l) = label else { return false };
    others.iter().any(|o| {
        label_intersects_bounds(Some(l), &rect_of(o.point.x, o.point.y, o.width, o.height))
    })
}
fn label_intersects_route_paths(
    label: Option<&FlowchartEdgeLabelLayout>,
    routes: &[FlowchartEdgeRoute],
) -> bool {
    let Some(l) = label else { return false };
    l.lines.iter().enumerate().any(|(li, line)| {
        let w = diagram_text_width(line) - 2;
        if w <= 0 {
            return false;
        }
        routes.iter().any(|r| {
            path_intersects_bounds(
                &r.points,
                &rect_of(l.point.x + 1, l.point.y + li as i32, w, 1),
                None,
            )
        })
    })
}
fn route_intersects_labels(
    route: &FlowchartEdgeRoute,
    labels: &[FlowchartEdgeLabelLayout],
) -> bool {
    labels.iter().any(|l| {
        l.lines.iter().enumerate().any(|(li, line)| {
            let w = diagram_text_width(line) - 2;
            w > 0
                && path_intersects_bounds(
                    &route.points,
                    &rect_of(l.point.x + 1, l.point.y + li as i32, w, 1),
                    None,
                )
        })
    })
}
fn paths_intersect(a: &[FlowchartPoint], b: &[FlowchartPoint]) -> bool {
    let occ: HashSet<Point> = orthogonal_path_points(a).into_iter().collect();
    orthogonal_path_points(b).iter().any(|p| occ.contains(p))
}
fn endpoint_disjoint(a: &FlowchartEdge, b: &FlowchartEdge) -> bool {
    a.from != b.from && a.from != b.to && a.to != b.from && a.to != b.to
}
fn endpoint_conflicts(route: &FlowchartEdgeRoute, others: &[FlowchartEdgeRoute]) -> bool {
    let (Some(s), Some(t)) = (route.points.first(), route.points.last()) else {
        return false;
    };
    others.iter().any(|o| {
        o.points.first().is_some_and(|p| p.x == t.x && p.y == t.y)
            || o.points.last().is_some_and(|p| p.x == s.x && p.y == s.y)
    })
}
fn path_runs_along_frame(points: &[FlowchartPoint], b: &FlowchartSubgraphBounds) -> bool {
    let right = b.left + b.width - 1;
    let bottom = b.top + b.height - 1;
    for i in 1..points.len() {
        let Some(seg) = segment_between(points[i - 1], points[i]) else {
            continue;
        };
        let span = segment_span(&seg);
        if seg.axis == Axis::X
            && (seg.from.y == b.top || seg.from.y == bottom)
            && span.end.min(right) > span.start.max(b.left)
        {
            return true;
        }
        if seg.axis == Axis::Y
            && (seg.from.x == b.left || seg.from.x == right)
            && span.end.min(bottom) > span.start.max(b.top)
        {
            return true;
        }
    }
    false
}
fn shortest(
    cands: &[FlowchartEdgeRoute],
    accept: impl Fn(&FlowchartEdgeRoute) -> bool,
) -> Option<FlowchartEdgeRoute> {
    let mut a: Vec<FlowchartEdgeRoute> = cands.iter().filter(|c| accept(c)).cloned().collect();
    a.sort_by_key(route_length);
    a.into_iter().next()
}

fn avoid_node_obstacles(
    route: &FlowchartEdgeRoute,
    routes: &[FlowchartEdgeRoute],
    bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    route_index: usize,
    diagram: &FlowchartDiagram,
) -> FlowchartEdgeRoute {
    let all_nodes: Vec<FlowchartNodeBounds> = bounds.values().cloned().collect();
    let all_frames: Vec<FlowchartSubgraphBounds> = sb
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    let sgs = &diagram.subgraphs;
    let contains = |sg: &FlowchartSubgraph, id: &str| subgraph_contains_member(sgs, sg, id);
    let owner = sgs.iter().rev().find(|sg| {
        if !contains(sg, &route.edge.from) || !contains(sg, &route.edge.to) {
            return false;
        }
        let children: Vec<&FlowchartSubgraph> = sgs
            .iter()
            .filter(|c| c.parent_id.as_deref() == Some(sg.id.as_str()))
            .collect();
        children
            .iter()
            .any(|c| c.id == route.edge.from || contains(c, &route.edge.from))
            && children
                .iter()
                .any(|c| c.id == route.edge.to || contains(c, &route.edge.to))
            && !children.iter().any(|c| {
                (c.id == route.edge.from || contains(c, &route.edge.from))
                    && (c.id == route.edge.to || contains(c, &route.edge.to))
            })
    });
    let owner_bounds: Option<FlowchartSubgraphBounds> =
        owner.and_then(|o| sb.and_then(|m| m.get(&o.id).cloned()));
    let leaves_owner = |c: &FlowchartEdgeRoute| -> bool {
        let Some(ob) = &owner_bounds else {
            return false;
        };
        c.points.iter().any(|p| {
            p.x <= ob.left
                || p.x >= ob.left + ob.width - 1
                || p.y <= ob.top
                || p.y >= ob.top + ob.height - 1
        })
    };
    let others: Vec<FlowchartEdgeRoute> = routes
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != route_index)
        .map(|(_, r)| r.clone())
        .collect();
    let other_labels: Vec<FlowchartEdgeLabelLayout> = others
        .iter()
        .filter(|o| !o.edge.label.is_empty())
        .map(|o| flowchart_route_label_layout(o, diagram_text_width))
        .collect();
    let intersects_node = |c: &FlowchartEdgeRoute| -> bool {
        all_nodes.iter().any(|b| {
            let (is_s, is_t) = (b.id == route.edge.from, b.id == route.edge.to);
            let allowed = if is_s && is_t {
                Some(AllowedContact::Both)
            } else if is_s {
                Some(AllowedContact::Source)
            } else if is_t {
                Some(AllowedContact::Target)
            } else {
                None
            };
            path_intersects_bounds(&c.points, &b.rect(), allowed)
        })
    };
    let source_sg: Option<FlowchartSubgraphBounds> = if bounds.contains_key(&route.edge.from) {
        None
    } else {
        sb.and_then(|m| m.get(&route.edge.from).cloned())
    };
    let intersects_source_title = |c: &FlowchartEdgeRoute| -> bool {
        let Some(s) = &source_sg else { return false };
        if s.label.is_empty() || c.points.first().is_none() {
            return false;
        }
        let conn =
            flowchart_source_connector(&FlowchartEndpointBounds::Subgraph(s.clone()), c.points[0]);
        let t = subgraph_title_bounds(s);
        conn.y >= t.top
            && conn.y < t.top + t.height
            && conn.x >= t.left
            && conn.x < t.left + t.width
    };
    let intersects_structural = |c: &FlowchartEdgeRoute| -> bool {
        intersects_node(c)
            || intersects_source_title(c)
            || all_frames.iter().any(|b| {
                path_runs_along_frame(&c.points, b)
                    || (!b.label.is_empty()
                        && path_intersects_bounds(&c.points, &subgraph_title_bounds(b), None))
            })
    };
    let intersects_routing = |c: &FlowchartEdgeRoute| -> bool {
        intersects_structural(c)
            || endpoint_conflicts(c, &others)
            || others.iter().any(|o| {
                endpoint_disjoint(&c.edge, &o.edge) && paths_intersect(&c.points, &o.points)
            })
    };
    let intersects_obstacle = |c: &FlowchartEdgeRoute| -> bool {
        let label = if c.edge.label.is_empty() {
            None
        } else {
            Some(flowchart_route_label_layout(c, diagram_text_width))
        };
        leaves_owner(c)
            || intersects_routing(c)
            || all_nodes
                .iter()
                .any(|b| label_intersects_bounds(label.as_ref(), &b.rect()))
            || all_frames
                .iter()
                .any(|b| label_intersects_frame(label.as_ref(), b))
            || label_intersects_labels(label.as_ref(), &other_labels)
            || label_intersects_route_paths(label.as_ref(), &others)
            || route_intersects_labels(c, &other_labels)
    };
    if !intersects_obstacle(route) {
        return route.clone();
    }
    let (Some(from), Some(to)) = (eps.get(&route.edge.from), eps.get(&route.edge.to)) else {
        return route.clone();
    };
    let (from, to) = (from.clone(), to.clone());
    let rrects: Vec<DiagramBounds> = all_nodes
        .iter()
        .map(|b| b.rect())
        .chain(all_frames.iter().map(|b| b.rect()))
        .collect();
    let rbx = rrects
        .iter()
        .map(|b| b.left + b.width - 1)
        .max()
        .unwrap_or(0)
        + BUS_CLEARANCE;
    let lbx = rrects.iter().map(|b| b.left).min().unwrap_or(0) - BUS_CLEARANCE;
    let tby = rrects.iter().map(|b| b.top).min().unwrap_or(0) - BUS_CLEARANCE;
    let bby = rrects
        .iter()
        .map(|b| b.top + b.height - 1)
        .max()
        .unwrap_or(0)
        + BUS_CLEARANCE;
    let dedup = |mut v: Vec<i32>, desc: bool| -> Vec<i32> {
        v.sort_unstable();
        if desc {
            v.reverse();
        }
        v.dedup();
        v
    };
    let rxs = dedup(
        {
            let mut v = vec![rbx];
            if let Some(o) = &owner_bounds {
                v.push(o.left + o.width - 2);
            }
            v.extend(
                other_labels
                    .iter()
                    .map(|l| rbx.max(l.point.x + l.width - 1 + NODE_CLEARANCE)),
            );
            v
        },
        false,
    );
    let lxs = dedup(
        {
            let mut v = vec![lbx];
            if let Some(o) = &owner_bounds {
                v.push(o.left + 1);
            }
            v.extend(
                other_labels
                    .iter()
                    .map(|l| lbx.min(l.point.x - NODE_CLEARANCE)),
            );
            v
        },
        true,
    );
    let tys = dedup(
        {
            let mut v = vec![tby];
            if let Some(o) = &owner_bounds {
                v.push(o.top + 1);
            }
            v.extend(
                other_labels
                    .iter()
                    .map(|l| tby.min(l.point.y - NODE_CLEARANCE)),
            );
            v
        },
        true,
    );
    let bys = dedup(
        {
            let mut v = vec![bby];
            if let Some(o) = &owner_bounds {
                v.push(o.top + o.height - 2);
            }
            v.extend(
                other_labels
                    .iter()
                    .map(|l| bby.max(l.point.y + l.height - 1 + NODE_CLEARANCE)),
            );
            v
        },
        false,
    );
    let limit = (((ROUTING_CANDIDATE_BUDGET / 4) as f64).sqrt().floor() as usize).max(1);
    let take = |v: Vec<i32>| {
        if v.len() > limit {
            v[..limit].to_vec()
        } else {
            v
        }
    };
    let (crx, clx, cty, cby) = (take(rxs), take(lxs), take(tys), take(bys));
    let mut buses: Vec<Lane> = Vec::new();
    buses.extend(clx.iter().map(|c| lane(Axis::X, *c)));
    buses.extend(crx.iter().map(|c| lane(Axis::X, *c)));
    buses.extend(cty.iter().map(|c| lane(Axis::Y, *c)));
    buses.extend(cby.iter().map(|c| lane(Axis::Y, *c)));
    let route_via_bus = |start: FlowchartPoint, tside: Side, bus: Lane| -> FlowchartEdgeRoute {
        let tr = to.rect();
        let end = bounds_side_point_outside(&tr, tside);
        let approach = shift_point(
            end,
            match tside {
                Side::Left => Direction::Left,
                Side::Right => Direction::Right,
                Side::Top => Direction::Up,
                Side::Bottom => Direction::Down,
            },
            1,
        );
        let mut n = route.clone();
        n.label_axis = if route.label_axis.is_some() {
            Some(if bus.axis == Axis::X {
                Axis::Y
            } else {
                Axis::X
            })
        } else {
            None
        };
        n.points = if bus.axis == Axis::X {
            path_through(&[
                start,
                Point {
                    x: bus.coordinate,
                    y: start.y,
                },
                Point {
                    x: bus.coordinate,
                    y: approach.y,
                },
                approach,
                end,
            ])
        } else {
            path_through(&[
                start,
                Point {
                    x: start.x,
                    y: bus.coordinate,
                },
                Point {
                    x: approach.x,
                    y: bus.coordinate,
                },
                approach,
                end,
            ])
        };
        n
    };
    if from.id() == to.id() {
        let fr = from.rect();
        let mut loops: Vec<FlowchartEdgeRoute> = Vec::new();
        for bx in &crx {
            for by in &cby {
                let mut n = route.clone();
                n.points = path_through(&[
                    bounds_side_point_outside(&fr, Side::Right),
                    Point {
                        x: *bx,
                        y: from.center_y(),
                    },
                    Point { x: *bx, y: *by },
                    Point {
                        x: from.center_x(),
                        y: *by,
                    },
                    bounds_side_point_outside(&fr, Side::Bottom),
                ]);
                loops.push(n);
            }
        }
        for by in &cby {
            for bx in &clx {
                let mut n = route.clone();
                n.points = path_through(&[
                    bounds_side_point_outside(&fr, Side::Bottom),
                    Point {
                        x: from.center_x(),
                        y: *by,
                    },
                    Point { x: *bx, y: *by },
                    Point {
                        x: *bx,
                        y: from.center_y(),
                    },
                    bounds_side_point_outside(&fr, Side::Left),
                ]);
                loops.push(n);
            }
        }
        for bx in &clx {
            for by in &cty {
                let mut n = route.clone();
                n.points = path_through(&[
                    bounds_side_point_outside(&fr, Side::Left),
                    Point {
                        x: *bx,
                        y: from.center_y(),
                    },
                    Point { x: *bx, y: *by },
                    Point {
                        x: from.center_x(),
                        y: *by,
                    },
                    bounds_side_point_outside(&fr, Side::Top),
                ]);
                loops.push(n);
            }
        }
        for by in &cty {
            for bx in &crx {
                let mut n = route.clone();
                n.points = path_through(&[
                    bounds_side_point_outside(&fr, Side::Top),
                    Point {
                        x: from.center_x(),
                        y: *by,
                    },
                    Point { x: *bx, y: *by },
                    Point {
                        x: *bx,
                        y: from.center_y(),
                    },
                    bounds_side_point_outside(&fr, Side::Right),
                ]);
                loops.push(n);
            }
        }
        return shortest(&loops, |c| !intersects_obstacle(c))
            .or_else(|| shortest(&loops, |c| !intersects_structural(c)))
            .unwrap_or_else(|| route.clone());
    }
    let cur_side = side_for_outside_point(&to, *route.points.last().unwrap());
    let preserved_targets: Vec<FlowchartEdgeRoute> = buses
        .iter()
        .map(|b| route_via_bus(route.points[0], cur_side, *b))
        .collect();
    let mut same_sides: Vec<FlowchartEdgeRoute> = Vec::new();
    for bx in &crx {
        let mut n = route.clone();
        n.label_axis = if route.label_axis.is_some() {
            Some(Axis::Y)
        } else {
            None
        };
        n.points = path_via_lane(
            endpoint_side_point(&from, Side::Right, PortRole::Source),
            lane(Axis::X, *bx),
            endpoint_side_point(&to, Side::Right, PortRole::Target),
        );
        same_sides.push(n);
    }
    for bx in &clx {
        let mut n = route.clone();
        n.label_axis = if route.label_axis.is_some() {
            Some(Axis::Y)
        } else {
            None
        };
        n.points = path_via_lane(
            endpoint_side_point(&from, Side::Left, PortRole::Source),
            lane(Axis::X, *bx),
            endpoint_side_point(&to, Side::Left, PortRole::Target),
        );
        same_sides.push(n);
    }
    for by in &cty {
        let mut n = route.clone();
        n.label_axis = if route.label_axis.is_some() {
            Some(Axis::X)
        } else {
            None
        };
        n.points = path_via_lane(
            endpoint_side_point(&from, Side::Top, PortRole::Source),
            lane(Axis::Y, *by),
            endpoint_side_point(&to, Side::Top, PortRole::Target),
        );
        same_sides.push(n);
    }
    for by in &cby {
        let mut n = route.clone();
        n.label_axis = if route.label_axis.is_some() {
            Some(Axis::X)
        } else {
            None
        };
        n.points = path_via_lane(
            endpoint_side_point(&from, Side::Bottom, PortRole::Source),
            lane(Axis::Y, *by),
            endpoint_side_point(&to, Side::Bottom, PortRole::Target),
        );
        same_sides.push(n);
    }
    let sides = [Side::Left, Side::Right, Side::Top, Side::Bottom];
    let preserved_sources: Vec<FlowchartEdgeRoute> = sides
        .iter()
        .flat_map(|ts| {
            buses
                .iter()
                .map(|b| route_via_bus(route.points[0], *ts, *b))
                .collect::<Vec<_>>()
        })
        .collect();
    let attachments: Vec<FlowchartEdgeRoute> = sides
        .iter()
        .flat_map(|ss| {
            sides.iter().flat_map(|ts| {
                buses
                    .iter()
                    .map(|b| {
                        route_via_bus(endpoint_side_point(&from, *ss, PortRole::Source), *ts, *b)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    if sb.is_some() {
        return shortest(&preserved_targets, |c| !intersects_obstacle(c))
            .or_else(|| shortest(&same_sides, |c| !intersects_obstacle(c)))
            .or_else(|| shortest(&preserved_sources, |c| !intersects_obstacle(c)))
            .or_else(|| shortest(&attachments, |c| !intersects_obstacle(c)))
            .or_else(|| shortest(&preserved_sources, |c| !intersects_structural(c)))
            .or_else(|| shortest(&attachments, |c| !intersects_structural(c)))
            .unwrap_or_else(|| route.clone());
    }
    same_sides
        .iter()
        .find(|c| !intersects_obstacle(c))
        .cloned()
        .or_else(|| shortest(&preserved_targets, |c| !intersects_obstacle(c)))
        .or_else(|| {
            attachments
                .iter()
                .find(|c| !intersects_obstacle(c))
                .cloned()
        })
        .or_else(|| shortest(&preserved_sources, |c| !intersects_obstacle(c)))
        .or_else(|| shortest(&attachments, |c| !intersects_structural(c)))
        .or_else(|| shortest(&preserved_sources, |c| !intersects_structural(c)))
        .unwrap_or_else(|| route.clone())
}

fn avoid_label_overlap(
    route: &FlowchartEdgeRoute,
    others: &[FlowchartEdgeRoute],
    bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    target_width: Option<i32>,
    include_label_width: bool,
) -> FlowchartEdgeRoute {
    if route.edge.label.is_empty() {
        return route.clone();
    }
    let node_bounds: Vec<DiagramBounds> = bounds.values().map(|b| b.rect()).collect();
    let frames: Vec<FlowchartSubgraphBounds> = sb
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    let other_labels: Vec<FlowchartEdgeLabelLayout> = others
        .iter()
        .filter(|o| !o.edge.label.is_empty())
        .map(|o| flowchart_route_label_layout(o, diagram_text_width))
        .collect();
    let mut conn_bounds: Vec<DiagramBounds> = Vec::new();
    for o in others {
        let (Some(src), Some(sp)) = (eps.get(&o.edge.from), o.points.first()) else {
            continue;
        };
        let c = flowchart_source_connector(src, *sp);
        conn_bounds.push(rect_of(c.x, c.y, 1, 1));
        conn_bounds.push(rect_of(sp.x, sp.y, 1, 1));
    }
    let has_parallel = others
        .iter()
        .any(|o| o.edge.from == route.edge.from && o.edge.to == route.edge.to);
    let intersects = |l: &FlowchartEdgeLabelLayout| -> bool {
        (target_width.is_some_and(|tw| {
            if has_parallel || !include_label_width {
                l.point.x > tw
            } else {
                l.point.x + l.width > tw
            }
        })) || node_bounds
            .iter()
            .any(|b| label_intersects_bounds(Some(l), b))
            || frames.iter().any(|b| label_intersects_frame(Some(l), b))
            || label_intersects_labels(Some(l), &other_labels)
            || label_intersects_route_paths(Some(l), others)
            || conn_bounds
                .iter()
                .any(|b| label_intersects_bounds(Some(l), b))
    };
    let current = flowchart_route_label_layout(route, diagram_text_width);
    if !intersects(&current) {
        return route.clone();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut remaining = ROUTING_CANDIDATE_BUDGET;
    macro_rules! avail {
        ($cand:expr) => {{
            remaining -= 1;
            let cand: Point = $cand;
            let k = format!("{}:{}", cand.x, cand.y);
            if seen.contains(&k) {
                false
            } else {
                seen.insert(k);
                !intersects(&FlowchartEdgeLabelLayout {
                    point: cand,
                    ..current.clone()
                })
            }
        }};
    }
    for index in 1..route.points.len() {
        if remaining <= 0 {
            break;
        }
        let Some(seg) = segment_between(route.points[index - 1], route.points[index]) else {
            continue;
        };
        let label = flowchart_edge_label_layout(
            &route.points,
            &route.edge.label,
            diagram_text_width,
            route.label_axis,
            Some(index - 1),
        );
        let fixed: Vec<Point> = if seg.axis == Axis::Y {
            vec![
                label.point,
                Point {
                    x: seg.from.x - label.width,
                    y: label.point.y,
                },
            ]
        } else {
            vec![
                label.point,
                Point {
                    x: label.point.x,
                    y: seg.from.y - label.height,
                },
                Point {
                    x: label.point.x,
                    y: seg.from.y + 1,
                },
            ]
        };
        for cand in fixed {
            if remaining <= 0 {
                return route.clone();
            }
            if avail!(cand) {
                let mut n = route.clone();
                n.label_point = Some(cand);
                return n;
            }
        }
        if seg.axis == Axis::Y {
            let bottom = seg.from.y.max(seg.to.y) - label.height + 1;
            let mut y = seg.from.y.min(seg.to.y);
            while y <= bottom && remaining > 0 {
                for x in [seg.from.x + 1, seg.from.x - label.width] {
                    let cand = Point { x, y };
                    if avail!(cand) {
                        let mut n = route.clone();
                        n.label_point = Some(cand);
                        return n;
                    }
                    if remaining <= 0 {
                        return route.clone();
                    }
                }
                y += 1;
            }
            continue;
        }
        let right = seg.from.x.max(seg.to.x) - label.width + 1;
        let mut x = seg.from.x.min(seg.to.x);
        while x <= right && remaining > 0 {
            for y in [seg.from.y, seg.from.y - label.height, seg.from.y + 1] {
                let cand = Point { x, y };
                if avail!(cand) {
                    let mut n = route.clone();
                    n.label_point = Some(cand);
                    return n;
                }
                if remaining <= 0 {
                    return route.clone();
                }
            }
            x += 1;
        }
    }
    if let Some(tw) = target_width
        && include_label_width
        && current.point.x + current.width > tw
    {
        let x = (tw - current.width).max(0);
        for dist in 0..100 {
            let ys = if dist == 0 {
                vec![current.point.y]
            } else {
                vec![current.point.y - dist, current.point.y + dist]
            };
            for y in ys {
                if y < 0 {
                    continue;
                }
                if intersects(&FlowchartEdgeLabelLayout {
                    point: Point { x, y },
                    ..current.clone()
                }) {
                    continue;
                }
                let mut n = route.clone();
                n.label_point = Some(Point { x, y });
                return n;
            }
        }
    }
    route.clone()
}

pub fn route_flowchart_edges(
    diagram: &FlowchartDiagram,
    bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
    dir_for: &dyn Fn(&FlowchartEdge) -> FlowchartDirection,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    target_width: Option<i32>,
    direction_aligned: bool,
    locked: Option<&indexmap::IndexMap<usize, FlowchartEdgeRoute>>,
) -> Vec<FlowchartEdgeRoute> {
    let routed_edges: Vec<FlowchartEdge> = diagram
        .edges
        .iter()
        .filter(|e| !e.order_only)
        .cloned()
        .collect();
    let routed = FlowchartDiagram {
        direction: diagram.direction,
        nodes: diagram.nodes.clone(),
        edges: routed_edges,
        subgraphs: diagram.subgraphs.clone(),
    };
    let mut eps: EndpointsMap = indexmap::IndexMap::new();
    if let Some(frames) = sb {
        for (id, b) in frames {
            eps.insert(id.clone(), FlowchartEndpointBounds::Subgraph(b.clone()));
        }
    }
    for (id, b) in bounds {
        eps.insert(id.clone(), FlowchartEndpointBounds::Node(b.clone()));
    }
    let mut handled: HashSet<usize> = HashSet::new();
    let mut routes: Vec<FlowchartEdgeRoute> = Vec::new();
    if let Some(l) = locked {
        for (eid, r) in l {
            routes.push(r.clone());
            handled.insert(*eid);
        }
    }
    let left_boundary: Option<i32> = if sb.is_some() {
        bounds
            .values()
            .map(|b| b.left)
            .chain(
                sb.map(|m| m.values().map(|b| b.left).collect::<Vec<_>>())
                    .unwrap_or_default(),
            )
            .min()
    } else {
        None
    };
    route_parallel_edges(
        &routed,
        &eps,
        dir_for,
        direction_aligned,
        &mut handled,
        &mut routes,
    );
    for direction in [FlowchartDirection::Lr, FlowchartDirection::Rl] {
        let he: Vec<FlowchartEdge> = routed
            .edges
            .iter()
            .filter(|e| !handled.contains(&e.id) && dir_for(e) == direction)
            .cloned()
            .collect();
        if he.is_empty() {
            continue;
        }
        let recs = horizontal_forward_records(&he, &eps, direction);
        route_horizontal_fan_out(&recs, &eps, direction, &mut handled, &mut routes);
        route_horizontal_fan_in(&recs, direction, &mut handled, &mut routes);
    }
    route_horizontal_subgraph_exit_fan_in(&routed, &eps, sb, &mut handled, &mut routes);
    route_horizontal_subgraph_entries(&routed, &eps, sb, &mut handled, &mut routes);
    for direction in [
        FlowchartDirection::Td,
        FlowchartDirection::Tb,
        FlowchartDirection::Bt,
    ] {
        let ve: Vec<FlowchartEdge> = routed
            .edges
            .iter()
            .filter(|e| !handled.contains(&e.id) && dir_for(e) == direction)
            .cloned()
            .collect();
        if ve.is_empty() {
            continue;
        }
        let recs = vertical_forward_records(&ve, &eps, direction);
        route_vertical_fan_out(&recs, direction, &mut handled, &mut routes);
        route_vertical_fan_in(&recs, direction, &mut handled, &mut routes);
    }
    for e in &routed.edges {
        if handled.contains(&e.id) {
            continue;
        }
        let (Some(f), Some(t)) = (eps.get(&e.from), eps.get(&e.to)) else {
            continue;
        };
        routes.push(FlowchartEdgeRoute::new(
            e.clone(),
            edge_path(f, t, dir_for(e), left_boundary),
        ));
    }
    for idx in (0..routes.len()).rev() {
        if locked.is_some_and(|l| l.contains_key(&routes[idx].edge.id)) {
            continue;
        }
        let cur = routes[idx].clone();
        routes[idx] = avoid_node_obstacles(&cur, &routes, bounds, &eps, sb, idx, &routed);
    }
    let sgs = &diagram.subgraphs;
    let containers = |id: &str| -> HashSet<String> {
        let by_id: HashMap<String, &FlowchartSubgraph> =
            sgs.iter().map(|s| (s.id.clone(), s)).collect();
        let mut ids = HashSet::new();
        let mut cur: Option<&FlowchartSubgraph> = match by_id.get(id) {
            Some(d) => d.parent_id.as_ref().and_then(|p| by_id.get(p)).copied(),
            None => sgs.iter().find(|s| s.node_ids.iter().any(|n| n == id)),
        };
        while let Some(c) = cur {
            ids.insert(c.id.clone());
            cur = c.parent_id.as_ref().and_then(|p| by_id.get(p).copied());
        }
        ids
    };
    let _grouped_label_unused = |e: &FlowchartEdge| -> bool {
        let fc = containers(&e.from);
        if !containers(&e.to).iter().any(|id| fc.contains(id)) {
            return false;
        }
        let targets: HashSet<String> = routed
            .edges
            .iter()
            .filter(|c| !c.label.is_empty() && c.from == e.from)
            .map(|c| c.to.clone())
            .collect();
        let sources: HashSet<String> = routed
            .edges
            .iter()
            .filter(|c| !c.label.is_empty() && c.to == e.to)
            .map(|c| c.from.clone())
            .collect();
        targets.len() > 1 || sources.len() > 1
    };
    let mut resolved: Vec<FlowchartEdgeRoute> = Vec::new();
    for idx in 0..routes.len() {
        let route = routes[idx].clone();
        if locked.is_some_and(|l| l.contains_key(&route.edge.id)) {
            resolved.push(route);
            continue;
        }
        let grouped = grouped_label_edge(&route.edge, &containers, &routed);
        let others: Vec<FlowchartEdgeRoute> = resolved
            .iter()
            .cloned()
            .chain(routes[idx + 1..].iter().cloned())
            .collect();
        let etw = if target_width.is_some() && !sgs.is_empty() && grouped {
            target_width.map(|tw| (tw - 5).max(1))
        } else {
            target_width
        };
        resolved.push(avoid_label_overlap(
            &route,
            &others,
            bounds,
            &eps,
            sb,
            etw,
            sgs.is_empty() || grouped,
        ));
    }
    resolved
}

fn grouped_label_edge(
    e: &FlowchartEdge,
    containers: &dyn Fn(&str) -> HashSet<String>,
    routed: &FlowchartDiagram,
) -> bool {
    let fc = containers(&e.from);
    if !containers(&e.to).iter().any(|id| fc.contains(id)) {
        return false;
    }
    let targets: HashSet<String> = routed
        .edges
        .iter()
        .filter(|c| !c.label.is_empty() && c.from == e.from)
        .map(|c| c.to.clone())
        .collect();
    let sources: HashSet<String> = routed
        .edges
        .iter()
        .filter(|c| !c.label.is_empty() && c.to == e.to)
        .map(|c| c.from.clone())
        .collect();
    targets.len() > 1 || sources.len() > 1
}

pub fn avoid_flowchart_frame_borders(
    routes: &mut [FlowchartEdgeRoute],
    bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
    sb: &indexmap::IndexMap<String, FlowchartSubgraphBounds>,
) {
    let mut eps: EndpointsMap = indexmap::IndexMap::new();
    for (id, b) in sb {
        eps.insert(id.clone(), FlowchartEndpointBounds::Subgraph(b.clone()));
    }
    for (id, b) in bounds {
        eps.insert(id.clone(), FlowchartEndpointBounds::Node(b.clone()));
    }
    let inside = |n: &FlowchartEndpointBounds, f: &FlowchartSubgraphBounds| {
        n.id() != f.id
            && n.left() >= f.left
            && n.top() >= f.top
            && n.left() + n.width() <= f.left + f.width
            && n.top() + n.height() <= f.top + f.height
    };
    let frames: Vec<FlowchartSubgraphBounds> = sb.values().cloned().collect();
    for route in routes.iter_mut() {
        let source = eps.get(&route.edge.from).cloned();
        let target = eps.get(&route.edge.to).cloned();
        for frame in &frames {
            let inward = source.is_some()
                && target.is_some()
                && inside(source.as_ref().unwrap(), frame)
                && inside(target.as_ref().unwrap(), frame);
            let right = frame.left + frame.width - 1;
            let bottom = frame.top + frame.height - 1;
            let mut pts: Vec<FlowchartPoint> = vec![route.points[0]];
            for i in 1..route.points.len() {
                let (from, to) = (route.points[i - 1], route.points[i]);
                let Some(seg) = segment_between(from, to) else {
                    continue;
                };
                let span = segment_span(&seg);
                let hside =
                    if seg.axis == Axis::X && span.end.min(right) > span.start.max(frame.left) {
                        if seg.from.y == frame.top {
                            Some(Side::Top)
                        } else if seg.from.y == bottom {
                            Some(Side::Bottom)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                let vside =
                    if seg.axis == Axis::Y && span.end.min(bottom) > span.start.max(frame.top) {
                        if seg.from.x == frame.left {
                            Some(Side::Left)
                        } else if seg.from.x == right {
                            Some(Side::Right)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                if hside.is_none() && vside.is_none() {
                    pts.push(to);
                    continue;
                }
                let offset = if let Some(h) = hside {
                    if h == Side::Top {
                        frame.top + if inward { 1 } else { -1 }
                    } else {
                        bottom + if inward { -1 } else { 1 }
                    }
                } else if vside == Some(Side::Left) {
                    frame.left + if inward { 1 } else { -1 }
                } else {
                    right + if inward { -1 } else { 1 }
                };
                if hside.is_some() {
                    pts.extend([
                        Point {
                            x: from.x,
                            y: offset,
                        },
                        Point { x: to.x, y: offset },
                        to,
                    ]);
                } else {
                    pts.extend([
                        Point {
                            x: offset,
                            y: from.y,
                        },
                        Point { x: offset, y: to.y },
                        to,
                    ]);
                }
            }
            route.points = path_through(&pts);
        }
    }
}

fn side_for_outside_point(b: &FlowchartEndpointBounds, p: FlowchartPoint) -> Side {
    if p.x < b.left() {
        Side::Left
    } else if p.x >= b.left() + b.width() {
        Side::Right
    } else if p.y < b.top() {
        Side::Top
    } else {
        Side::Bottom
    }
}
fn connector_char(s: Side) -> &'static str {
    match s {
        Side::Left => "┤",
        Side::Right => "├",
        Side::Top => "┴",
        Side::Bottom => "┬",
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FlowchartSourceConnector {
    pub x: i32,
    pub y: i32,
    pub char: &'static str,
}

pub fn flowchart_source_connector(
    from: &FlowchartEndpointBounds,
    sp: FlowchartPoint,
) -> FlowchartSourceConnector {
    let side = side_for_outside_point(from, sp);
    let r = from.rect();
    let conn = bounds_side_point(&r, side, false);
    FlowchartSourceConnector {
        x: if side == Side::Top || side == Side::Bottom {
            sp.x
        } else {
            conn.x
        },
        y: if side == Side::Left || side == Side::Right {
            sp.y
        } else {
            conn.y
        },
        char: connector_char(side),
    }
}
pub fn _point_helper(p: Point) -> Point {
    point(p.x, p.y)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bounds(id: &str, l: i32, t: i32) -> FlowchartNodeBounds {
        FlowchartNodeBounds {
            id: id.into(),
            width: 5,
            height: 3,
            lines: vec![id.into()],
            left: l,
            top: t,
            center_x: l + 2,
            center_y: t + 1,
        }
    }
    fn diagram(d: FlowchartDirection, edges: Vec<FlowchartEdge>) -> FlowchartDiagram {
        FlowchartDiagram {
            direction: d,
            nodes: vec![],
            edges,
            subgraphs: vec![],
        }
    }
    fn edge(id: usize, f: &str, t: &str, l: &str) -> FlowchartEdge {
        FlowchartEdge::new(id, f, t, l)
    }
    fn map_of(v: Vec<FlowchartNodeBounds>) -> indexmap::IndexMap<String, FlowchartNodeBounds> {
        v.into_iter().map(|b| (b.id.clone(), b)).collect()
    }
    fn route(
        d: FlowchartDirection,
        edges: Vec<FlowchartEdge>,
        m: indexmap::IndexMap<String, FlowchartNodeBounds>,
    ) -> Vec<FlowchartEdgeRoute> {
        route_flowchart_edges(&diagram(d, edges), &m, &|_| d, None, None, false, None)
    }
    #[test]
    fn horiz_simple() {
        let r = route(
            FlowchartDirection::Lr,
            vec![edge(0, "A", "B", "")],
            map_of(vec![bounds("A", 0, 0), bounds("B", 20, 0)]),
        );
        assert_eq!(r[0].points, vec![point(5, 1), point(19, 1)]);
    }
    #[test]
    fn horiz_reverse() {
        let r = route(
            FlowchartDirection::Rl,
            vec![edge(0, "A", "B", "")],
            map_of(vec![bounds("A", 20, 0), bounds("B", 0, 0)]),
        );
        assert_eq!(r[0].points, vec![point(19, 1), point(5, 1)]);
    }
    #[test]
    fn horiz_back_above() {
        let r = route(
            FlowchartDirection::Lr,
            vec![edge(0, "B", "A", "")],
            map_of(vec![bounds("A", 0, 0), bounds("B", 20, 0)]),
        );
        assert_eq!(
            r[0].points,
            vec![point(22, -1), point(22, -4), point(2, -4), point(2, -1)]
        );
    }
    #[test]
    fn fan_out_bus() {
        let r = route(
            FlowchartDirection::Lr,
            vec![edge(0, "A", "B", ""), edge(1, "A", "C", "")],
            map_of(vec![
                bounds("A", 0, 6),
                bounds("B", 20, 0),
                bounds("C", 20, 12),
            ]),
        );
        assert_eq!(
            r[0].points,
            vec![point(5, 7), point(8, 7), point(8, 1), point(19, 1)]
        );
        assert_eq!(
            r[1].points,
            vec![point(5, 7), point(8, 7), point(8, 13), point(19, 13)]
        );
    }
    #[test]
    fn fan_overlap_each_once() {
        let r = route(
            FlowchartDirection::Lr,
            vec![
                edge(0, "A", "C", ""),
                edge(1, "A", "D", ""),
                edge(2, "B", "C", ""),
                edge(3, "B", "D", ""),
            ],
            map_of(vec![
                bounds("A", 0, 0),
                bounds("B", 0, 12),
                bounds("C", 24, 0),
                bounds("D", 24, 12),
            ]),
        );
        assert_eq!(r.len(), 4);
        let mut n: Vec<String> = r
            .iter()
            .map(|x| format!("{}->{}", x.edge.from, x.edge.to))
            .collect();
        n.sort();
        assert_eq!(n, vec!["A->C", "A->D", "B->C", "B->D"]);
    }
    #[test]
    fn vertical_back_left() {
        let r = route(
            FlowchartDirection::Td,
            vec![edge(0, "B", "A", "")],
            map_of(vec![bounds("A", 0, 0), bounds("B", 0, 12)]),
        );
        assert_eq!(
            r[0].points,
            vec![point(-1, 13), point(-4, 13), point(-4, 1), point(-1, 1)]
        );
    }
    #[test]
    fn self_edge() {
        let r = route(
            FlowchartDirection::Td,
            vec![edge(0, "A", "A", "")],
            map_of(vec![bounds("A", 0, 0)]),
        );
        assert_eq!(
            r[0].points,
            vec![
                point(5, 1),
                point(8, 1),
                point(8, 4),
                point(2, 4),
                point(2, 3)
            ]
        );
    }
    #[test]
    fn parallel_lanes() {
        let r = route(
            FlowchartDirection::Lr,
            vec![edge(0, "A", "B", "first"), edge(1, "A", "B", "second")],
            map_of(vec![bounds("A", 0, 0), bounds("B", 20, 0)]),
        );
        assert_eq!(r.len(), 2);
        let distinct: HashSet<String> = r.iter().map(|x| format!("{:?}", x.points)).collect();
        assert_eq!(distinct.len(), 2);
    }
    #[test]
    fn parallel_multiline_spacing() {
        let r = route(
            FlowchartDirection::Lr,
            vec![
                edge(0, "A", "B", "first"),
                edge(1, "A", "B", "second 1<br/>second 2<br/>second 3"),
                edge(2, "A", "B", "third 1<br/>third 2<br/>third 3"),
            ],
            map_of(vec![bounds("A", 0, 0), bounds("B", 20, 0)]),
        );
        assert!(
            r[2].points[1].y > r[1].points[1].y + 3,
            "{:?}",
            r.iter().map(|x| &x.points).collect::<Vec<_>>()
        );
    }
    #[test]
    fn same_column_vertical_ports() {
        let r = route(
            FlowchartDirection::Lr,
            vec![edge(0, "A", "B", "rollback")],
            map_of(vec![bounds("A", 20, 0), bounds("B", 20, 8)]),
        );
        assert_eq!(r[0].points, vec![point(22, 3), point(22, 7)]);
    }
    #[test]
    fn overlapping_rl_vertical_ports() {
        let r = route(
            FlowchartDirection::Rl,
            vec![edge(0, "A", "B", "merge")],
            map_of(vec![bounds("A", 1, 8), bounds("B", 0, 0)]),
        );
        assert_eq!(r[0].points, vec![point(2, 7), point(2, 3)]);
    }
}
