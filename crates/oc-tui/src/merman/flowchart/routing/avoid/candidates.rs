//! Candidate reroutes: bus lanes outside the obstacles, self loops, same-side and bus routes.

use super::super::paths::endpoint_side_point;
use super::super::{BUS_CLEARANCE, NODE_CLEARANCE, PortRole, ROUTING_CANDIDATE_BUDGET};
use super::obstacles::Obstacles;
use crate::merman::core::geometry::{
    Axis, DiagramBounds, Direction, Lane, Point, Side, bounds_side_point_outside, lane,
    path_through, path_via_lane, shift_point,
};
use crate::merman::flowchart::types::{
    FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartPoint,
};

/// Bus coordinates on each side, nearest first and capped by the candidate budget.
pub(super) struct BusLanes {
    /// Right-hand vertical buses.
    pub(super) crx: Vec<i32>,
    /// Left-hand vertical buses.
    pub(super) clx: Vec<i32>,
    /// Top horizontal buses.
    pub(super) cty: Vec<i32>,
    /// Bottom horizontal buses.
    pub(super) cby: Vec<i32>,
}

fn dedup(mut v: Vec<i32>, desc: bool) -> Vec<i32> {
    v.sort_unstable();
    if desc {
        v.reverse();
    }
    v.dedup();
    v
}

impl BusLanes {
    pub(super) fn new(obs: &Obstacles) -> Self {
        let owner_bounds = &obs.owner_bounds;
        let other_labels = &obs.other_labels;
        let rrects: Vec<DiagramBounds> = obs
            .all_nodes
            .iter()
            .map(|b| b.rect())
            .chain(obs.all_frames.iter().map(|b| b.rect()))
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
        let rxs = dedup(
            {
                let mut v = vec![rbx];
                if let Some(o) = owner_bounds {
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
                if let Some(o) = owner_bounds {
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
                if let Some(o) = owner_bounds {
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
                if let Some(o) = owner_bounds {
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
        BusLanes {
            crx: take(rxs),
            clx: take(lxs),
            cty: take(tys),
            cby: take(bys),
        }
    }

    /// Every bus as a lane: left, right, top, then bottom.
    pub(super) fn buses(&self) -> Vec<Lane> {
        let mut buses: Vec<Lane> = Vec::new();
        buses.extend(self.clx.iter().map(|c| lane(Axis::X, *c)));
        buses.extend(self.crx.iter().map(|c| lane(Axis::X, *c)));
        buses.extend(self.cty.iter().map(|c| lane(Axis::Y, *c)));
        buses.extend(self.cby.iter().map(|c| lane(Axis::Y, *c)));
        buses
    }
}

/// The label axis for a route running along a lane on `axis`, if the route has one.
fn cross_label_axis(route: &FlowchartEdgeRoute, axis: Axis) -> Option<Axis> {
    if route.label_axis.is_some() {
        Some(if axis == Axis::X { Axis::Y } else { Axis::X })
    } else {
        None
    }
}

/// Route from `start` along `bus` into the target's `tside`.
pub(super) fn route_via_bus(
    route: &FlowchartEdgeRoute,
    to: &FlowchartEndpointBounds,
    start: FlowchartPoint,
    tside: Side,
    bus: Lane,
) -> FlowchartEdgeRoute {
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
    n.label_axis = cross_label_axis(route, bus.axis);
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
}

/// A self loop leaving `start`, turning at the bus corner `(bx, by)`, and entering `end`.
/// `x_first` loops reach the vertical bus first; the others reach the horizontal bus first.
#[allow(clippy::too_many_arguments)]
fn corner_loop(
    route: &FlowchartEdgeRoute,
    from: &FlowchartEndpointBounds,
    start: Side,
    end: Side,
    bx: i32,
    by: i32,
    x_first: bool,
) -> FlowchartEdgeRoute {
    let fr = from.rect();
    let on_x = Point {
        x: bx,
        y: from.center_y(),
    };
    let on_y = Point {
        x: from.center_x(),
        y: by,
    };
    let (first, last) = if x_first { (on_x, on_y) } else { (on_y, on_x) };
    let mut n = route.clone();
    n.points = path_through(&[
        bounds_side_point_outside(&fr, start),
        first,
        Point { x: bx, y: by },
        last,
        bounds_side_point_outside(&fr, end),
    ]);
    n
}

/// Self-loop candidates around each corner: right-bottom, bottom-left, left-top, top-right.
pub(super) fn self_loops(
    route: &FlowchartEdgeRoute,
    from: &FlowchartEndpointBounds,
    lanes: &BusLanes,
) -> Vec<FlowchartEdgeRoute> {
    let mut loops: Vec<FlowchartEdgeRoute> = Vec::new();
    for bx in &lanes.crx {
        for by in &lanes.cby {
            loops.push(corner_loop(
                route,
                from,
                Side::Right,
                Side::Bottom,
                *bx,
                *by,
                true,
            ));
        }
    }
    for by in &lanes.cby {
        for bx in &lanes.clx {
            loops.push(corner_loop(
                route,
                from,
                Side::Bottom,
                Side::Left,
                *bx,
                *by,
                false,
            ));
        }
    }
    for bx in &lanes.clx {
        for by in &lanes.cty {
            loops.push(corner_loop(
                route,
                from,
                Side::Left,
                Side::Top,
                *bx,
                *by,
                true,
            ));
        }
    }
    for by in &lanes.cty {
        for bx in &lanes.crx {
            loops.push(corner_loop(
                route,
                from,
                Side::Top,
                Side::Right,
                *bx,
                *by,
                false,
            ));
        }
    }
    loops
}

/// Routes leaving and entering the same side through one bus: right, left, top, then bottom.
pub(super) fn same_side_routes(
    route: &FlowchartEdgeRoute,
    from: &FlowchartEndpointBounds,
    to: &FlowchartEndpointBounds,
    lanes: &BusLanes,
) -> Vec<FlowchartEdgeRoute> {
    let groups = [
        (&lanes.crx, Side::Right, Axis::X),
        (&lanes.clx, Side::Left, Axis::X),
        (&lanes.cty, Side::Top, Axis::Y),
        (&lanes.cby, Side::Bottom, Axis::Y),
    ];
    let mut same_sides: Vec<FlowchartEdgeRoute> = Vec::new();
    for (coords, side, axis) in groups {
        for c in coords {
            let mut n = route.clone();
            n.label_axis = cross_label_axis(route, axis);
            n.points = path_via_lane(
                endpoint_side_point(from, side, PortRole::Source),
                lane(axis, *c),
                endpoint_side_point(to, side, PortRole::Target),
            );
            same_sides.push(n);
        }
    }
    same_sides
}
