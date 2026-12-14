//! Intersection tests between paths, labels, frames, and bounds.

use crate::merman::core::geometry::{
    Axis, DiagramBounds, Point, orthogonal_path_points, segment_between, segment_span,
};
use crate::merman::core::text::diagram_text_width;
use crate::merman::flowchart::labels::FlowchartEdgeLabelLayout;
use crate::merman::flowchart::types::{
    FlowchartEdge, FlowchartEdgeRoute, FlowchartPoint, FlowchartSubgraphBounds,
};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AllowedContact {
    Source,
    Target,
    Both,
}

pub(super) fn path_intersects_bounds(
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
pub(super) fn rect_of(l: i32, t: i32, w: i32, h: i32) -> DiagramBounds {
    DiagramBounds {
        left: l,
        top: t,
        width: w,
        height: h,
        center_x: 0,
        center_y: 0,
    }
}
pub(super) fn label_intersects_bounds(
    label: Option<&FlowchartEdgeLabelLayout>,
    b: &DiagramBounds,
) -> bool {
    let Some(l) = label else { return false };
    l.point.x < b.left + b.width
        && l.point.x + l.width > b.left
        && l.point.y < b.top + b.height
        && l.point.y + l.height > b.top
}
pub(super) fn label_intersects_frame(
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
pub(super) fn label_intersects_labels(
    label: Option<&FlowchartEdgeLabelLayout>,
    others: &[FlowchartEdgeLabelLayout],
) -> bool {
    let Some(l) = label else { return false };
    others.iter().any(|o| {
        label_intersects_bounds(Some(l), &rect_of(o.point.x, o.point.y, o.width, o.height))
    })
}
pub(super) fn label_intersects_route_paths(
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
pub(super) fn route_intersects_labels(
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
pub(super) fn paths_intersect(a: &[FlowchartPoint], b: &[FlowchartPoint]) -> bool {
    let occ: HashSet<Point> = orthogonal_path_points(a).into_iter().collect();
    orthogonal_path_points(b).iter().any(|p| occ.contains(p))
}
pub(super) fn endpoint_disjoint(a: &FlowchartEdge, b: &FlowchartEdge) -> bool {
    a.from != b.from && a.from != b.to && a.to != b.from && a.to != b.to
}
pub(super) fn endpoint_conflicts(
    route: &FlowchartEdgeRoute,
    others: &[FlowchartEdgeRoute],
) -> bool {
    let (Some(s), Some(t)) = (route.points.first(), route.points.last()) else {
        return false;
    };
    others.iter().any(|o| {
        o.points.first().is_some_and(|p| p.x == t.x && p.y == t.y)
            || o.points.last().is_some_and(|p| p.x == s.x && p.y == s.y)
    })
}
pub(super) fn path_runs_along_frame(
    points: &[FlowchartPoint],
    b: &FlowchartSubgraphBounds,
) -> bool {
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
pub(super) fn shortest(
    cands: &[FlowchartEdgeRoute],
    accept: impl Fn(&FlowchartEdgeRoute) -> bool,
) -> Option<FlowchartEdgeRoute> {
    let mut a: Vec<FlowchartEdgeRoute> = cands.iter().filter(|c| accept(c)).cloned().collect();
    a.sort_by_key(route_length);
    a.into_iter().next()
}
