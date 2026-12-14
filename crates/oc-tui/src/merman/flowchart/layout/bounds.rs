//! Bounds translation, subgraph bounds from children, and subgraph label-side selection.

use super::ranks::visual_length;
use super::{SUBGRAPH_PADDING_BOTTOM, SUBGRAPH_PADDING_TOP, SUBGRAPH_PADDING_X};
use crate::merman::core::geometry::{
    DiagramBounds, diagram_bounds_from_bounds, diagram_bounds_from_points, segment_between,
    segment_span, translate_diagram_bounds,
};
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::flowchart::labels::flowchart_route_label_layout;
use crate::merman::flowchart::routing::flowchart_source_connector;
use crate::merman::flowchart::types::{
    FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartNodeBounds, FlowchartPoint,
    FlowchartSubgraphBounds, LabelSide,
};
use std::collections::HashSet;

fn translate_bounds(b: &mut DiagramBounds, dx: i32, dy: i32) {
    translate_diagram_bounds(b, dx, dy)
}
pub(super) fn node_bounds_translate(b: &mut FlowchartNodeBounds, dx: i32, dy: i32) {
    let mut r = b.rect();
    translate_bounds(&mut r, dx, dy);
    b.left = r.left;
    b.top = r.top;
    b.center_x = r.center_x;
    b.center_y = r.center_y;
}
pub(super) fn translate_routes(routes: &mut [FlowchartEdgeRoute], dx: i32, dy: i32) {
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
pub(super) fn freeze_route_label_points(routes: &mut [FlowchartEdgeRoute]) {
    for r in routes.iter_mut() {
        if r.edge.label.is_empty() || r.label_point.is_some() {
            continue;
        }
        r.label_point = Some(
            super::super::labels::flowchart_edge_label_layout(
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
pub(super) fn bounds_from_children(ch: &[DiagramBounds]) -> Option<DiagramBounds> {
    diagram_bounds_from_bounds(ch)
}

pub(super) fn subgraph_bound_from_children(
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
pub(super) fn label_slot(b: &FlowchartSubgraphBounds, side: LabelSide) -> DiagramBounds {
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
pub(super) fn route_overlaps_slot(
    route: &FlowchartEdgeRoute,
    b: &FlowchartSubgraphBounds,
    slot: &DiagramBounds,
    node_ids: &HashSet<String>,
) -> bool {
    if route.edge.from == b.id
        && !node_ids.contains(&b.id)
        && let Some(first) = route.points.first()
    {
        let c = flowchart_source_connector(&FlowchartEndpointBounds::Subgraph(b.clone()), *first);
        if c.x >= slot.left
            && c.x < slot.left + slot.width
            && c.y >= slot.top
            && c.y < slot.top + slot.height
        {
            return true;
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
pub(super) fn choose_subgraph_label_side(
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
pub(super) fn subgraph_route_bounds(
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
pub(super) fn route_render_bounds(routes: &[FlowchartEdgeRoute]) -> Vec<DiagramBounds> {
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
