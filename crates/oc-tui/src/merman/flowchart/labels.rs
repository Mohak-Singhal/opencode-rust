//! Port of upstream `flowchart/labels.ts`.
use super::types::{FlowchartEdgeRoute, FlowchartPoint};
use crate::merman::core::geometry::{
    Axis, Direction, Point, Segment, centered_span_start, clamp_point, inset_span, midpoint,
    point_on_segment, segment_between, segment_span, shift_point, span_capacity,
};
use crate::merman::core::text::{
    measure_diagram_label_width, pad_diagram_label_line, split_diagram_lines,
};

pub const LABEL_BUS_CLEARANCE: i32 = 3;
pub const LABEL_NODE_CLEARANCE: i32 = 2;
pub const LABEL_LINE_CLEARANCE: i32 = 2;
pub const LABEL_TERMINAL_CLEARANCE: i32 = 1;
pub type MeasureFn = fn(&str) -> i32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartEdgeLabelLayout {
    pub lines: Vec<String>,
    pub point: FlowchartPoint,
    pub width: i32,
    pub height: i32,
}

pub fn flowchart_label_text(label: &str) -> String {
    pad_diagram_label_line(label)
}
pub fn flowchart_label_width(label: &str, m: MeasureFn) -> i32 {
    measure_diagram_label_width(label, m)
}
fn minimum_inline_label_length(w: i32) -> i32 {
    w + LABEL_LINE_CLEARANCE * 2 - 1
}
pub fn flowchart_horizontal_label_rank_gap(w: i32) -> i32 {
    minimum_inline_label_length(w) + LABEL_BUS_CLEARANCE + 1
}
pub fn flowchart_vertical_branch_label_gap(w: i32) -> i32 {
    minimum_inline_label_length(w) + LABEL_BUS_CLEARANCE + LABEL_NODE_CLEARANCE
}

fn inline_label_slot(seg: &Segment, w: i32) -> (i32, bool) {
    let slot = inset_span(segment_span(seg), LABEL_LINE_CLEARANCE);
    (centered_span_start(slot, w), span_capacity(slot) >= w)
}

fn segment_label_point(seg: &Segment, w: i32, h: i32) -> FlowchartPoint {
    if seg.axis == Axis::X {
        let (x, fits) = inline_label_slot(seg, w);
        if h == 1 && fits {
            return Point { x, y: seg.from.y };
        }
        if h > 1 {
            return shift_point(Point { x, y: seg.from.y }, Direction::Up, h);
        }
        return clamp_point(
            shift_point(
                shift_point(seg.from, seg.direction, LABEL_LINE_CLEARANCE),
                Direction::Up,
                h,
            ),
            Point { x: 0, y: 0 },
        );
    }
    let slot = inset_span(segment_span(seg), LABEL_TERMINAL_CLEARANCE);
    if span_capacity(slot) >= h {
        return clamp_point(
            Point {
                x: seg.from.x + 1,
                y: centered_span_start(slot, h),
            },
            Point { x: 0, y: 0 },
        );
    }
    let center = shift_point(
        point_on_segment(seg, midpoint(segment_span(seg))),
        Direction::Right,
        1,
    );
    clamp_point(
        shift_point(center, Direction::Up, (h - 1) / 2),
        Point { x: 0, y: 0 },
    )
}

fn best_label_segment(
    points: &[FlowchartPoint],
    w: i32,
    pref_axis: Option<Axis>,
    pref_seg: Option<usize>,
) -> Option<Segment> {
    let mut segs = Vec::new();
    for i in 1..points.len() {
        if let Some(s) = segment_between(points[i - 1], points[i]) {
            segs.push(s);
        }
    }
    if let Some(pi) = pref_seg
        && let Some(s) = segs.get(pi)
    {
        return Some(*s);
    }
    if let Some(ax) = pref_axis
        && let Some(s) = segs.iter().find(|s| s.axis == ax)
    {
        return Some(*s);
    }
    let (mut roomy, mut vert, mut longest) = (None, None, None);
    for s in &segs {
        if roomy.is_none() && s.axis == Axis::X && inline_label_slot(s, w).1 {
            roomy = Some(*s);
        }
        if vert.is_none() && s.axis == Axis::Y {
            vert = Some(*s);
        }
        if longest.is_none_or(|l: Segment| s.length > l.length) {
            longest = Some(*s);
        }
    }
    roomy.or(vert).or(longest)
}

fn flowchart_label_point(
    points: &[FlowchartPoint],
    w: i32,
    h: i32,
    pa: Option<Axis>,
    ps: Option<usize>,
) -> FlowchartPoint {
    match best_label_segment(points, w, pa, ps) {
        Some(s) => segment_label_point(&s, w, h),
        None => points.first().copied().unwrap_or(Point { x: 0, y: 0 }),
    }
}

pub fn flowchart_edge_label_layout(
    points: &[FlowchartPoint],
    label: &str,
    m: MeasureFn,
    pa: Option<Axis>,
    ps: Option<usize>,
) -> FlowchartEdgeLabelLayout {
    let lines: Vec<String> = split_diagram_lines(label)
        .iter()
        .map(|l| flowchart_label_text(l))
        .collect();
    let width = flowchart_label_width(label, m);
    let height = lines.len() as i32;
    FlowchartEdgeLabelLayout {
        point: flowchart_label_point(points, width, height, pa, ps),
        lines,
        width,
        height,
    }
}

pub fn flowchart_route_label_layout(
    route: &FlowchartEdgeRoute,
    m: MeasureFn,
) -> FlowchartEdgeLabelLayout {
    let lines: Vec<String> = split_diagram_lines(&route.edge.label)
        .iter()
        .map(|l| flowchart_label_text(l))
        .collect();
    let width = flowchart_label_width(&route.edge.label, m);
    let height = lines.len() as i32;
    FlowchartEdgeLabelLayout {
        point: route.label_point.unwrap_or_else(|| {
            flowchart_label_point(&route.points, width, height, route.label_axis, None)
        }),
        lines,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lenm(t: &str) -> i32 {
        t.len() as i32
    }
    #[test]
    fn vertical_beside_bus() {
        let l = flowchart_edge_label_layout(
            &[Point { x: 22, y: 3 }, Point { x: 22, y: 7 }],
            "rollback",
            lenm,
            None,
            None,
        );
        assert_eq!(l.point, Point { x: 23, y: 5 });
    }
    #[test]
    fn inline_only_when_fits() {
        assert_eq!(
            flowchart_edge_label_layout(
                &[Point { x: 0, y: 2 }, Point { x: 13, y: 2 }],
                "rollback",
                lenm,
                None,
                None
            )
            .point,
            Point { x: 2, y: 2 }
        );
        assert_eq!(
            flowchart_edge_label_layout(
                &[Point { x: 0, y: 2 }, Point { x: 9, y: 2 }],
                "rollback",
                lenm,
                None,
                None
            )
            .point,
            Point { x: 2, y: 1 }
        );
        assert_eq!(
            flowchart_edge_label_layout(
                &[Point { x: 0, y: 2 }, Point { x: 7, y: 2 }],
                "rollback",
                lenm,
                None,
                None
            )
            .point,
            Point { x: 2, y: 1 }
        );
    }
    #[test]
    fn vertical_bus_preferred() {
        let pts = [
            Point { x: 155, y: 5 },
            Point { x: 150, y: 5 },
            Point { x: 150, y: 9 },
            Point { x: 146, y: 9 },
        ];
        assert_eq!(
            flowchart_edge_label_layout(&pts, "rollback", lenm, None, None).point,
            Point { x: 151, y: 7 }
        );
    }
    #[test]
    fn side_route_bus() {
        let pts = [
            Point { x: 5, y: 2 },
            Point { x: 30, y: 2 },
            Point { x: 30, y: 10 },
            Point { x: 5, y: 10 },
        ];
        assert_eq!(
            flowchart_edge_label_layout(&pts, "parallel label", lenm, Some(Axis::Y), None).point,
            Point { x: 31, y: 6 }
        );
    }
    #[test]
    fn br_block() {
        let l = flowchart_edge_label_layout(
            &[Point { x: 0, y: 2 }, Point { x: 20, y: 2 }],
            "first<br/>second line",
            lenm,
            None,
            None,
        );
        assert_eq!(l.lines, vec![" first ", " second line "]);
        assert_eq!(l.width, 13);
        assert_eq!(l.height, 2);
    }
    #[test]
    fn multiline_horizontal_above() {
        let l = flowchart_edge_label_layout(
            &[Point { x: 0, y: 5 }, Point { x: 20, y: 5 }],
            "first<br/>second",
            lenm,
            None,
            None,
        );
        assert!(l.point.y + l.height <= 5);
    }
    #[test]
    fn multiline_vertical_centered() {
        let l = flowchart_edge_label_layout(
            &[Point { x: 22, y: 2 }, Point { x: 22, y: 10 }],
            "one<br/>two<br/>three",
            lenm,
            None,
            None,
        );
        assert_eq!(l.point, Point { x: 23, y: 5 });
        assert_eq!(l.height, 3);
    }
}
