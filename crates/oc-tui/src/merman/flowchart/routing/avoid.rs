//! Rerouting around node obstacles and overlapping labels.

use super::collisions::{
    label_intersects_bounds, label_intersects_frame, label_intersects_labels,
    label_intersects_route_paths, rect_of, shortest,
};
use super::frame::{flowchart_source_connector, side_for_outside_point};
use super::paths::endpoint_side_point;
use super::{EndpointsMap, PortRole, ROUTING_CANDIDATE_BUDGET};
use crate::merman::core::geometry::{Axis, DiagramBounds, Point, Side, segment_between};
use crate::merman::core::text::diagram_text_width;
use crate::merman::flowchart::labels::{
    FlowchartEdgeLabelLayout, flowchart_edge_label_layout, flowchart_route_label_layout,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartEdgeRoute, FlowchartNodeBounds, FlowchartSubgraphBounds,
};
use candidates::{BusLanes, route_via_bus, same_side_routes, self_loops};
use obstacles::Obstacles;
use std::collections::HashSet;

mod candidates;
mod obstacles;

pub(super) fn avoid_node_obstacles(
    route: &FlowchartEdgeRoute,
    routes: &[FlowchartEdgeRoute],
    bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    route_index: usize,
    diagram: &FlowchartDiagram,
) -> FlowchartEdgeRoute {
    let obs = Obstacles::new(route, routes, bounds, sb, route_index, diagram);
    let clear = |c: &FlowchartEdgeRoute| !obs.intersects_obstacle(c);
    let structural = |c: &FlowchartEdgeRoute| !obs.intersects_structural(c);
    if clear(route) {
        return route.clone();
    }
    let (Some(from), Some(to)) = (eps.get(&route.edge.from), eps.get(&route.edge.to)) else {
        return route.clone();
    };
    let (from, to) = (from.clone(), to.clone());
    let lanes = BusLanes::new(&obs);
    let buses = lanes.buses();
    if from.id() == to.id() {
        let loops = self_loops(route, &from, &lanes);
        return shortest(&loops, clear)
            .or_else(|| shortest(&loops, structural))
            .unwrap_or_else(|| route.clone());
    }
    let cur_side = side_for_outside_point(
        &to,
        *route
            .points
            .last()
            .expect("routes always have at least one point"),
    );
    let preserved_targets: Vec<FlowchartEdgeRoute> = buses
        .iter()
        .map(|b| route_via_bus(route, &to, route.points[0], cur_side, *b))
        .collect();
    let same_sides = same_side_routes(route, &from, &to, &lanes);
    let sides = [Side::Left, Side::Right, Side::Top, Side::Bottom];
    let preserved_sources: Vec<FlowchartEdgeRoute> = sides
        .iter()
        .flat_map(|ts| {
            buses
                .iter()
                .map(|b| route_via_bus(route, &to, route.points[0], *ts, *b))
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
                        route_via_bus(
                            route,
                            &to,
                            endpoint_side_point(&from, *ss, PortRole::Source),
                            *ts,
                            *b,
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    if sb.is_some() {
        return shortest(&preserved_targets, clear)
            .or_else(|| shortest(&same_sides, clear))
            .or_else(|| shortest(&preserved_sources, clear))
            .or_else(|| shortest(&attachments, clear))
            .or_else(|| shortest(&preserved_sources, structural))
            .or_else(|| shortest(&attachments, structural))
            .unwrap_or_else(|| route.clone());
    }
    same_sides
        .iter()
        .find(|c| clear(c))
        .cloned()
        .or_else(|| shortest(&preserved_targets, clear))
        .or_else(|| attachments.iter().find(|c| clear(c)).cloned())
        .or_else(|| shortest(&preserved_sources, clear))
        .or_else(|| shortest(&attachments, structural))
        .or_else(|| shortest(&preserved_sources, structural))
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
