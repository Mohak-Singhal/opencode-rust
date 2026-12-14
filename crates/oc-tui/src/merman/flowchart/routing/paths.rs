//! Edge travel predicates and the basic edge path shapes (forward, back, self, parallel).

use super::frame::flowchart_source_connector;
use super::{BUS_CLEARANCE, PortRole};
use crate::merman::core::geometry::{
    Axis, DiagramBounds, Direction, Point, Side, after_farthest_coordinate, bounds_center,
    bounds_side_point_outside, center_coordinate, lane, opposite_side, orthogonal_path_with,
    path_via_lane, side_for_direction, snap_coordinate, with_coordinate,
};
use crate::merman::core::text::diagram_text_width;
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::flowchart::labels::flowchart_route_label_layout;
use crate::merman::flowchart::types::{
    FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartPoint,
    FlowchartSubgraphBounds, LabelSide,
};

pub(super) fn is_vertical_direction(d: FlowchartDirection) -> bool {
    matches!(
        d,
        FlowchartDirection::Tb | FlowchartDirection::Td | FlowchartDirection::Bt
    )
}
pub(super) fn vertical_travel(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
) -> Direction {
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
    if title.left > sg.left + 1 {
        return Point {
            x: title.left - 1,
            y: port.y,
        };
    }
    port
}
pub(super) fn endpoint_side_point(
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
pub(super) fn self_edge_path(b: &FlowchartEndpointBounds, off: i32) -> Vec<FlowchartPoint> {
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
pub(super) fn parallel_edge_path(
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
pub(super) fn label_height(e: &FlowchartEdge) -> i32 {
    if e.label.is_empty() {
        0
    } else {
        split_diagram_lines(&e.label).len() as i32
    }
}
pub(super) fn right_render_extent(r: &FlowchartEdgeRoute) -> i32 {
    let mut right = r.points.iter().map(|p| p.x).max().unwrap_or(0);
    if !r.edge.label.is_empty() {
        let l = flowchart_route_label_layout(r, diagram_text_width);
        right = right.max(l.point.x + l.width - 1);
    }
    right
}
pub(super) fn parallel_lane_axis(
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
) -> Axis {
    if (to.center_x() - from.center_x()).abs() >= (to.center_y() - from.center_y()).abs() {
        Axis::Y
    } else {
        Axis::X
    }
}
pub(super) fn edge_path(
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
