//! Port of upstream `core/geometry.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagramBounds {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
}
pub type Bounds = DiagramBounds;
pub type DiagramPoint = Point;

pub trait BoundsLike {
    fn bounds_rect(&self) -> DiagramBounds;
}
impl BoundsLike for DiagramBounds {
    fn bounds_rect(&self) -> DiagramBounds {
        *self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub from: Point,
    pub to: Point,
    pub axis: Axis,
    pub direction: Direction,
    pub length: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lane {
    pub axis: Axis,
    pub coordinate: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: i32,
    pub end: i32,
}

pub fn point(x: i32, y: i32) -> Point {
    Point { x, y }
}

pub fn diagram_bounds_from_rect(left: i32, top: i32, width: i32, height: i32) -> DiagramBounds {
    DiagramBounds {
        left,
        top,
        width,
        height,
        center_x: left + width / 2,
        center_y: top + height / 2,
    }
}

pub fn translate_diagram_bounds(bounds: &mut DiagramBounds, dx: i32, dy: i32) {
    bounds.left += dx;
    bounds.top += dy;
    bounds.center_x += dx;
    bounds.center_y += dy;
}

pub fn diagram_bounds_from_bounds(bounds: &[DiagramBounds]) -> Option<DiagramBounds> {
    if bounds.is_empty() {
        return None;
    }
    let left = bounds
        .iter()
        .map(|b| b.left)
        .min()
        .expect("bounds is non-empty");
    let top = bounds
        .iter()
        .map(|b| b.top)
        .min()
        .expect("bounds is non-empty");
    let right = bounds
        .iter()
        .map(|b| b.left + b.width)
        .max()
        .expect("bounds is non-empty");
    let bottom = bounds
        .iter()
        .map(|b| b.top + b.height)
        .max()
        .expect("bounds is non-empty");
    Some(diagram_bounds_from_rect(
        left,
        top,
        right - left,
        bottom - top,
    ))
}

pub fn diagram_bounds_from_points(points: &[Point]) -> Option<DiagramBounds> {
    if points.is_empty() {
        return None;
    }
    let left = points
        .iter()
        .map(|p| p.x)
        .min()
        .expect("points is non-empty");
    let top = points
        .iter()
        .map(|p| p.y)
        .min()
        .expect("points is non-empty");
    let right = points
        .iter()
        .map(|p| p.x)
        .max()
        .expect("points is non-empty");
    let bottom = points
        .iter()
        .map(|p| p.y)
        .max()
        .expect("points is non-empty");
    Some(diagram_bounds_from_rect(
        left,
        top,
        right - left + 1,
        bottom - top + 1,
    ))
}

pub fn coordinate(point: Point, axis: Axis) -> i32 {
    match axis {
        Axis::X => point.x,
        Axis::Y => point.y,
    }
}

pub fn with_coordinate(point: Point, axis: Axis, value: i32) -> Point {
    match axis {
        Axis::X => Point {
            x: value,
            y: point.y,
        },
        Axis::Y => Point {
            x: point.x,
            y: value,
        },
    }
}

pub fn shift_point(point: Point, direction: Direction, distance: i32) -> Point {
    match direction {
        Direction::Left => Point {
            x: point.x - distance,
            y: point.y,
        },
        Direction::Right => Point {
            x: point.x + distance,
            y: point.y,
        },
        Direction::Up => Point {
            x: point.x,
            y: point.y - distance,
        },
        Direction::Down => Point {
            x: point.x,
            y: point.y + distance,
        },
    }
}

pub fn clamp_point(point: Point, min: Point) -> Point {
    Point {
        x: point.x.max(min.x),
        y: point.y.max(min.y),
    }
}

pub fn same_point(left: Point, right: Point) -> bool {
    left.x == right.x && left.y == right.y
}

pub fn direction_axis(direction: Direction) -> Axis {
    match direction {
        Direction::Left | Direction::Right => Axis::X,
        Direction::Up | Direction::Down => Axis::Y,
    }
}

pub fn direction_sign(direction: Direction) -> i32 {
    match direction {
        Direction::Left | Direction::Up => -1,
        Direction::Right | Direction::Down => 1,
    }
}

pub fn side_for_direction(direction: Direction) -> Side {
    match direction {
        Direction::Left => Side::Left,
        Direction::Right => Side::Right,
        Direction::Up => Side::Top,
        Direction::Down => Side::Bottom,
    }
}

pub fn opposite_side(side: Side) -> Side {
    match side {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
        Side::Top => Side::Bottom,
        Side::Bottom => Side::Top,
    }
}

pub fn direction_between(from: Point, to: Point) -> Option<Direction> {
    if from.y == to.y {
        if to.x > from.x {
            return Some(Direction::Right);
        }
        if to.x < from.x {
            return Some(Direction::Left);
        }
    }
    if from.x == to.x {
        if to.y > from.y {
            return Some(Direction::Down);
        }
        if to.y < from.y {
            return Some(Direction::Up);
        }
    }
    None
}

pub fn bounds_center(bounds: &DiagramBounds) -> Point {
    point(bounds.center_x, bounds.center_y)
}

pub fn bounds_side_point<B: BoundsLike>(bounds: &B, side: Side, outside: bool) -> Point {
    let b = bounds.bounds_rect();
    match side {
        Side::Left => point(b.left - if outside { 1 } else { 0 }, b.center_y),
        Side::Right => point(b.left + b.width - if outside { 0 } else { 1 }, b.center_y),
        Side::Top => point(b.center_x, b.top - if outside { 1 } else { 0 }),
        Side::Bottom => point(b.center_x, b.top + b.height - if outside { 0 } else { 1 }),
    }
}
pub fn bounds_side_point_outside<B: BoundsLike>(bounds: &B, side: Side) -> Point {
    bounds_side_point(bounds, side, true)
}

pub fn center_coordinate<B: BoundsLike>(bounds: &B, axis: Axis) -> i32 {
    let b = bounds.bounds_rect();
    match axis {
        Axis::X => b.center_x,
        Axis::Y => b.center_y,
    }
}

pub fn snap_coordinate(source: i32, target: i32, tolerance: i32) -> i32 {
    if (source - target).abs() <= tolerance {
        target
    } else {
        source
    }
}

pub fn path_through(points: &[Point]) -> Vec<Point> {
    let mut path: Vec<Point> = Vec::new();
    for next in points {
        if path.last().is_none_or(|p: &Point| !same_point(*p, *next)) {
            path.push(*next);
        }
    }
    path
}

pub fn lane(axis: Axis, coordinate: i32) -> Lane {
    Lane { axis, coordinate }
}

pub fn path_via_lane(start: Point, route_lane: Lane, end: Point) -> Vec<Point> {
    path_through(&[
        start,
        with_coordinate(start, route_lane.axis, route_lane.coordinate),
        with_coordinate(end, route_lane.axis, route_lane.coordinate),
        end,
    ])
}

fn dominant_axis(start: Point, end: Point) -> Axis {
    if (end.x - start.x).abs() >= (end.y - start.y).abs() {
        Axis::X
    } else {
        Axis::Y
    }
}

fn terminal_lane(start: Point, end: Point, axis: Axis, terminal_clearance: i32) -> i32 {
    let sc = coordinate(start, axis);
    let ec = coordinate(end, axis);
    let delta = ec - sc;
    let sign = delta.signum();
    if sign == 0 {
        return ec;
    }
    ec - sign * terminal_clearance.min((delta.abs() - 1).max(1))
}

pub fn orthogonal_path_with(
    start: Point,
    end: Point,
    preferred_axis: Option<Axis>,
    terminal_clearance: Option<i32>,
) -> Vec<Point> {
    if start.x == end.x || start.y == end.y {
        return path_through(&[start, end]);
    }
    let lane_axis = preferred_axis.unwrap_or_else(|| dominant_axis(start, end));
    path_via_lane(
        start,
        lane(
            lane_axis,
            terminal_lane(start, end, lane_axis, terminal_clearance.unwrap_or(4)),
        ),
        end,
    )
}
pub fn orthogonal_path_default(start: Point, end: Point) -> Vec<Point> {
    orthogonal_path_with(start, end, None, None)
}

pub fn segment_between(from: Point, to: Point) -> Option<Segment> {
    let direction = direction_between(from, to)?;
    let axis = direction_axis(direction);
    Some(Segment {
        from,
        to,
        axis,
        direction,
        length: (coordinate(to, axis) - coordinate(from, axis)).abs(),
    })
}

pub fn walk_orthogonal_segment<F: FnMut(Point) -> bool>(
    from: Point,
    to: Point,
    include_start: bool,
    mut visit: F,
) {
    let Some(direction) = direction_between(from, to) else {
        return;
    };
    let (dx, dy) = match direction {
        Direction::Right => (1, 0),
        Direction::Left => (-1, 0),
        Direction::Down => (0, 1),
        Direction::Up => (0, -1),
    };
    let mut cursor = if include_start {
        from
    } else {
        point(from.x + dx, from.y + dy)
    };
    while !same_point(cursor, to) {
        if !visit(cursor) {
            return;
        }
        cursor = point(cursor.x + dx, cursor.y + dy);
    }
}

pub fn orthogonal_path_points(points: &[Point]) -> Vec<Point> {
    let mut path: Vec<Point> = Vec::new();
    if points.len() < 2 {
        return path;
    }
    for index in 1..points.len() {
        let from = points[index - 1];
        let to = points[index];
        let Some(direction) = direction_between(from, to) else {
            continue;
        };
        let (dx, dy) = match direction {
            Direction::Right => (1, 0),
            Direction::Left => (-1, 0),
            Direction::Down => (0, 1),
            Direction::Up => (0, -1),
        };
        let mut cursor = if path.is_empty() {
            from
        } else {
            point(from.x + dx, from.y + dy)
        };
        loop {
            path.push(cursor);
            if same_point(cursor, to) {
                break;
            }
            cursor = point(cursor.x + dx, cursor.y + dy);
        }
    }
    path
}

pub fn ordered_span(left: i32, right: i32) -> Span {
    if left <= right {
        Span {
            start: left,
            end: right,
        }
    } else {
        Span {
            start: right,
            end: left,
        }
    }
}
pub fn segment_span(segment: &Segment) -> Span {
    ordered_span(
        coordinate(segment.from, segment.axis),
        coordinate(segment.to, segment.axis),
    )
}
pub fn point_on_segment(segment: &Segment, v: i32) -> Point {
    with_coordinate(segment.from, segment.axis, v)
}
pub fn inset_span(span: Span, amount: i32) -> Span {
    Span {
        start: span.start + amount,
        end: span.end - amount,
    }
}
pub fn span_capacity(span: Span) -> i32 {
    (span.end - span.start + 1).max(0)
}
pub fn centered_span_start(span: Span, width: i32) -> i32 {
    span.start + (span_capacity(span) - width).div_euclid(2)
}
pub fn midpoint(span: Span) -> i32 {
    ((span.start as f64 + span.end as f64) / 2.0 + 0.5).floor() as i32
}
pub fn advance_coordinate(origin: i32, direction: Direction, distance: i32) -> i32 {
    origin + direction_sign(direction) * distance
}

pub fn before_nearest_coordinate(
    points: &[Point],
    axis: Axis,
    direction: Direction,
    clearance: i32,
) -> i32 {
    let nearest = if direction_sign(direction) > 0 {
        points
            .iter()
            .map(|p| coordinate(*p, axis))
            .min()
            .unwrap_or(0)
    } else {
        points
            .iter()
            .map(|p| coordinate(*p, axis))
            .max()
            .unwrap_or(0)
    };
    advance_coordinate(nearest, direction, -clearance)
}
pub fn after_farthest_coordinate(
    points: &[Point],
    axis: Axis,
    direction: Direction,
    clearance: i32,
) -> i32 {
    let farthest = if direction_sign(direction) > 0 {
        points
            .iter()
            .map(|p| coordinate(*p, axis))
            .max()
            .unwrap_or(0)
    } else {
        points
            .iter()
            .map(|p| coordinate(*p, axis))
            .min()
            .unwrap_or(0)
    };
    advance_coordinate(farthest, direction, clearance)
}
pub fn keep_before(preferred: i32, boundary: i32, direction: Direction) -> i32 {
    if direction_sign(direction) > 0 {
        preferred.min(boundary)
    } else {
        preferred.max(boundary)
    }
}
pub fn keep_after(preferred: i32, boundary: i32, direction: Direction) -> i32 {
    if direction_sign(direction) > 0 {
        preferred.max(boundary)
    } else {
        preferred.min(boundary)
    }
}

#[cfg(test)]
mod tests {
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
}
