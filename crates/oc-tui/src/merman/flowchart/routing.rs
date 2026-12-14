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

mod avoid;
mod collisions;
mod fan;
mod frame;
mod paths;

use avoid::{avoid_label_overlap, avoid_node_obstacles};
use collisions::{
    AllowedContact, endpoint_conflicts, endpoint_disjoint, label_intersects_bounds,
    label_intersects_frame, label_intersects_labels, label_intersects_route_paths,
    path_intersects_bounds, path_runs_along_frame, paths_intersect, rect_of,
    route_intersects_labels, shortest,
};
use fan::{
    horizontal_forward_records, route_horizontal_fan_in, route_horizontal_fan_out,
    route_horizontal_subgraph_entries, route_horizontal_subgraph_exit_fan_in, route_parallel_edges,
    route_vertical_fan_in, route_vertical_fan_out, subgraph_contains_member,
    vertical_forward_records,
};
use frame::side_for_outside_point;
pub use frame::{
    _point_helper, FlowchartSourceConnector, avoid_flowchart_frame_borders,
    flowchart_source_connector,
};
pub use paths::subgraph_title_bounds;
use paths::{
    edge_path, endpoint_side_point, is_vertical_direction, label_height, parallel_edge_path,
    parallel_lane_axis, right_render_extent, self_edge_path, vertical_travel,
};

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

#[cfg(test)]
mod tests;
