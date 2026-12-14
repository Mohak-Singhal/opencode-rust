//! Keeping routes off subgraph frame borders, and source connector glyphs.

use super::EndpointsMap;
use crate::merman::core::geometry::{
    Axis, Point, Side, bounds_side_point, path_through, point, segment_between, segment_span,
};
use crate::merman::flowchart::types::{
    FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartNodeBounds, FlowchartPoint,
    FlowchartSubgraphBounds,
};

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
                && inside(
                    source.as_ref().expect("source checked is_some above"),
                    frame,
                )
                && inside(
                    target.as_ref().expect("target checked is_some above"),
                    frame,
                );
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

pub(super) fn side_for_outside_point(b: &FlowchartEndpointBounds, p: FlowchartPoint) -> Side {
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
