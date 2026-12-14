//! Tests for flowchart edge routing.

use super::*;
use crate::merman::core::geometry::point;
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
