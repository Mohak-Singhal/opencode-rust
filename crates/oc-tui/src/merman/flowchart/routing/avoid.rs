//! Rerouting around node obstacles and overlapping labels.

use super::collisions::{
    AllowedContact, endpoint_conflicts, endpoint_disjoint, label_intersects_bounds,
    label_intersects_frame, label_intersects_labels, label_intersects_route_paths,
    path_intersects_bounds, path_runs_along_frame, paths_intersect, rect_of,
    route_intersects_labels, shortest,
};
use super::fan::subgraph_contains_member;
use super::frame::{flowchart_source_connector, side_for_outside_point};
use super::paths::{endpoint_side_point, subgraph_title_bounds};
use super::{BUS_CLEARANCE, EndpointsMap, NODE_CLEARANCE, PortRole, ROUTING_CANDIDATE_BUDGET};
use crate::merman::core::geometry::{
    Axis, DiagramBounds, Direction, Lane, Point, Side, bounds_side_point_outside, lane,
    path_through, path_via_lane, segment_between, shift_point,
};
use crate::merman::core::text::diagram_text_width;
use crate::merman::flowchart::labels::{
    FlowchartEdgeLabelLayout, flowchart_edge_label_layout, flowchart_route_label_layout,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartNodeBounds,
    FlowchartPoint, FlowchartSubgraph, FlowchartSubgraphBounds,
};
use std::collections::HashSet;

pub(super) fn avoid_node_obstacles(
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
        if s.label.is_empty() || c.points.is_empty() {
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

pub(super) fn avoid_label_overlap(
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
