use super::*;
#[test]
fn directions_only_orthogonal() {
    assert_eq!(
        direction_between(point(1, 2), point(5, 2)),
        Some(Direction::Right)
    );
    assert_eq!(
        direction_between(point(1, 2), point(1, 0)),
        Some(Direction::Up)
    );
    assert_eq!(direction_between(point(1, 2), point(5, 4)), None);
    assert_eq!(direction_between(point(1, 2), point(1, 2)), None);
}
#[test]
fn bounds_side_points() {
    let b = DiagramBounds {
        left: 10,
        top: 4,
        width: 8,
        height: 5,
        center_x: 14,
        center_y: 6,
    };
    assert_eq!(bounds_side_point(&b, Side::Left, false), point(10, 6));
    assert_eq!(bounds_side_point_outside(&b, Side::Left), point(9, 6));
    assert_eq!(bounds_side_point(&b, Side::Right, false), point(17, 6));
    assert_eq!(bounds_side_point_outside(&b, Side::Right), point(18, 6));
    assert_eq!(bounds_side_point(&b, Side::Top, false), point(14, 4));
    assert_eq!(bounds_side_point_outside(&b, Side::Bottom), point(14, 9));
}
#[test]
fn bounds_helpers() {
    let mut b = diagram_bounds_from_rect(2, 3, 5, 4);
    assert_eq!(
        b,
        DiagramBounds {
            left: 2,
            top: 3,
            width: 5,
            height: 4,
            center_x: 4,
            center_y: 5
        }
    );
    translate_diagram_bounds(&mut b, 3, -1);
    assert_eq!(
        b,
        DiagramBounds {
            left: 5,
            top: 2,
            width: 5,
            height: 4,
            center_x: 7,
            center_y: 4
        }
    );
    assert_eq!(
        diagram_bounds_from_bounds(&[b, diagram_bounds_from_rect(0, 0, 2, 2)]),
        Some(DiagramBounds {
            left: 0,
            top: 0,
            width: 10,
            height: 6,
            center_x: 5,
            center_y: 3
        })
    );
    assert_eq!(
        diagram_bounds_from_points(&[point(2, 2), point(4, 5)]),
        Some(DiagramBounds {
            left: 2,
            top: 2,
            width: 3,
            height: 4,
            center_x: 3,
            center_y: 4
        })
    );
}
#[test]
fn paths_through_lanes() {
    assert_eq!(
        path_through(&[point(0, 0), point(0, 0), point(3, 0)]),
        vec![point(0, 0), point(3, 0)]
    );
    assert_eq!(
        path_via_lane(point(0, 0), lane(Axis::X, 4), point(8, 3)),
        vec![point(0, 0), point(4, 0), point(4, 3), point(8, 3)]
    );
}
#[test]
fn orthogonal_terminal_lane() {
    assert_eq!(
        orthogonal_path_default(point(0, 0), point(10, 4)),
        vec![point(0, 0), point(6, 0), point(6, 4), point(10, 4)]
    );
}
#[test]
fn walk_excludes_endpoints() {
    let mut v = Vec::new();
    walk_orthogonal_segment(point(0, 0), point(3, 0), false, |p| {
        v.push(p);
        true
    });
    assert_eq!(v, vec![point(1, 0), point(2, 0)]);
}
#[test]
fn path_points_include_endpoints() {
    assert_eq!(
        orthogonal_path_points(&[point(0, 0), point(3, 0), point(3, 2)]),
        vec![
            point(0, 0),
            point(1, 0),
            point(2, 0),
            point(3, 0),
            point(3, 1),
            point(3, 2)
        ]
    );
}
