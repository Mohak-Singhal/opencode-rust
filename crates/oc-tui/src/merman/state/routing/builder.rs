//! The path builder: departures and the per-route-kind path shapes.

use super::planning::inner_connector_x;
use super::{
    NotePositionSideApproach, PathPoint, RenderCell, RenderLabel, RoutePlan,
    measure_state_transition_label,
};
use crate::merman::core::drawing::BORDER_ROUNDED;
use crate::merman::core::geometry::{DiagramPoint, Direction};
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;

pub(super) struct Builder {
    pub(super) route: RoutePlan,
    pub(super) cells: Vec<RenderCell>,
    pub(super) path: Vec<PathPoint>,
    pub(super) label: Option<RenderLabel>,
}
impl Builder {
    fn add_cell(&mut self, ch: &str, x: i32, y: i32) {
        self.cells.push(RenderCell::Char {
            x,
            y,
            ch: ch.to_string(),
        });
        self.path.push(DiagramPoint { x, y });
    }
    fn add_arrow(&mut self, dir: Direction, x: i32, y: i32) {
        self.cells.push(RenderCell::Arrow {
            x,
            y,
            direction: dir,
        });
        self.path.push(DiagramPoint { x, y });
    }
    fn add_point(&mut self, x: i32, y: i32) {
        self.path.push(DiagramPoint { x, y });
    }
    fn add_label(&mut self, x: i32, y: i32, label: &str) {
        let (lines, _, _) = measure_state_transition_label(label);
        if !lines.is_empty() {
            self.label = Some(RenderLabel { x, y, lines });
        }
    }
    fn hline(&mut self, from_x: i32, to_x: i32, y: i32, dir: i32) {
        let mut x = from_x;
        loop {
            self.add_cell("─", x, y);
            if dir == 1 {
                if x >= to_x {
                    break;
                }
            } else if x <= to_x {
                break;
            }
            x += dir;
        }
    }
    fn vline(&mut self, x: i32, from_y: i32, to_y: i32, dir: i32) {
        let mut y = from_y;
        loop {
            self.add_cell("│", x, y);
            if dir == 1 {
                if y >= to_y {
                    break;
                }
            } else if y <= to_y {
                break;
            }
            y += dir;
        }
    }
}

pub(super) const ROUNDED: crate::merman::core::drawing::BorderCharacters = BORDER_ROUNDED;

fn right_departure(b: &mut Builder, bounds: &BoxBounds) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(
        ROUNDED.left_t,
        bounds.left + bounds.width - 1,
        bounds.center_y,
    );
}
fn left_departure(b: &mut Builder, bounds: &BoxBounds) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.right_t, bounds.left, bounds.center_y);
}
fn bottom_departure(b: &mut Builder, bounds: &BoxBounds, x: i32) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.top_t, x, bounds.top + bounds.height - 1);
}
fn top_departure(b: &mut Builder, bounds: &BoxBounds, x: i32) {
    if bounds.width <= 1 || bounds.height <= 1 {
        return;
    }
    b.add_cell(ROUNDED.bottom_t, x, bounds.top);
}

pub(super) fn add_horizontal_forward(b: &mut Builder, left_to_right: bool) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let y = from.center_y;
    if left_to_right {
        right_departure(b, &from);
    } else {
        left_departure(b, &from);
    }
    let step = if left_to_right { 1 } else { -1 };
    let start_x = if left_to_right {
        from.left + from.width
    } else {
        from.left - 1
    };
    let end_x = if left_to_right {
        to.left - 1
    } else {
        to.left + to.width
    };
    b.hline(start_x, end_x - step, y, step);
    if b.route.base.target_is_hidden_marker {
        b.add_cell("─", end_x, y);
    } else {
        b.add_arrow(
            if left_to_right {
                Direction::Right
            } else {
                Direction::Left
            },
            end_x,
            y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, y);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let label_x = start_x.min(end_x) + (((end_x - start_x).abs() - mw) / 2).max(1);
    b.add_label(label_x, (y - mh).max(0), &t.label);
}

pub(super) fn add_self_transition(b: &mut Builder, lane: i32) {
    let bounds = b.route.base.from.clone();
    let t = b.route.base.transition.clone();
    if bounds.width <= 1 || bounds.height <= 1 {
        let rail_x = bounds.left + 4 + lane * 4;
        let rail_y = bounds.top + 2 + lane * 2;
        b.hline(bounds.left + 1, rail_x - 1, bounds.top, 1);
        b.add_cell("╮", rail_x, bounds.top);
        b.vline(rail_x, bounds.top + 1, rail_y - 1, 1);
        b.add_cell("╯", rail_x, rail_y);
        b.hline(rail_x - 1, bounds.left + 1, rail_y, -1);
        b.add_cell("╰", bounds.left, rail_y);
        let mut y = rail_y - 1;
        while y > bounds.top + 1 {
            b.add_cell("│", bounds.left, y);
            y -= 1;
        }
        b.add_arrow(Direction::Up, bounds.left, bounds.top + 1);
        b.add_point(bounds.left, bounds.top);
        if !t.label.is_empty() {
            b.add_label(
                rail_x + 2,
                if lane == 0 {
                    bounds.top + 1
                } else {
                    rail_y - 1
                },
                &t.label,
            );
        }
        return;
    }
    let source_x = bounds.left + (bounds.width / 3).max(2);
    let bottom_y = bounds.top + bounds.height - 1;
    let rail_y = bottom_y + 2 + lane * 3;
    // JS: Math.max(sourceX+3, left + Math.min(width-3, Math.ceil(width*2/3))) + lane*4
    let target_x = ((source_x + 3)
        .max(bounds.left + (((bounds.width * 2) + 2) / 3).min(bounds.width - 3)))
        + lane * 4;
    bottom_departure(b, &bounds, source_x);
    b.vline(source_x, bottom_y + 1, rail_y - 1, 1);
    b.add_cell("╰", source_x, rail_y);
    for x in source_x + 1..target_x {
        b.add_cell("─", x, rail_y);
    }
    b.add_cell("╯", target_x, rail_y);
    let mut y = rail_y - 1;
    while y > bottom_y + 1 {
        b.add_cell("│", target_x, y);
        y -= 1;
    }
    b.add_arrow(Direction::Up, target_x, bottom_y + 1);
    if !t.label.is_empty() {
        b.add_label(
            target_x + 2,
            if lane == 0 { bottom_y + 1 } else { rail_y - 1 },
            &t.label,
        );
    }
}

fn outside_bottom_y(b: &BoxBounds) -> i32 {
    b.top + b.height
}
fn outside_top_y(b: &BoxBounds) -> i32 {
    b.top - 1
}

pub(super) fn add_bottom_lane(b: &mut Builder, rail_y: i32, approach_x: i32) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let source_x = from.center_x;
    let target_x = if to.width > 1 {
        if source_x > to.center_x {
            to.left + 1
        } else {
            to.left + to.width - 2
        }
    } else {
        to.center_x
    };
    let cuts = target_x >= from.left && target_x < from.left + from.width;
    let rail_target_x = if cuts {
        (from.left + from.width).max(to.left + to.width) + 2
    } else {
        approach_x
    };
    let source_bottom = outside_bottom_y(&from);
    let target_bottom = outside_bottom_y(&to);
    bottom_departure(b, &from, source_x);
    b.vline(source_x, source_bottom, rail_y - 1, 1);
    b.add_cell(
        if source_x > rail_target_x {
            "╯"
        } else {
            "╰"
        },
        source_x,
        rail_y,
    );
    if source_x != rail_target_x {
        let step = if source_x < rail_target_x { 1 } else { -1 };
        let mut x = source_x + step;
        while x != rail_target_x {
            b.add_cell("─", x, rail_y);
            x += step;
        }
    }
    b.add_cell(
        if source_x > rail_target_x {
            "╰"
        } else {
            "╯"
        },
        rail_target_x,
        rail_y,
    );
    let mut y = rail_y - 1;
    while y > target_bottom {
        b.add_cell("│", rail_target_x, y);
        y -= 1;
    }
    if rail_target_x != target_x {
        b.add_cell(
            if rail_target_x < target_x {
                "╭"
            } else {
                "╮"
            },
            rail_target_x,
            target_bottom,
        );
        let step = if rail_target_x < target_x { 1 } else { -1 };
        let mut x = rail_target_x + step;
        while x != target_x {
            b.add_cell("─", x, target_bottom);
            x += step;
        }
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", target_x, target_bottom);
    } else {
        b.add_arrow(Direction::Up, target_x, target_bottom);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let room = (source_x - rail_target_x).abs() - 2;
    let label_x = if mw <= room {
        source_x.min(rail_target_x) + (((source_x - rail_target_x).abs() - mw) / 2).max(1)
    } else {
        rail_target_x + 2
    };
    b.add_label(label_x, (rail_y - mh).max(0), &t.label);
}

pub(super) fn add_top_feedback(b: &mut Builder, rail_y: i32) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let source_x = from.center_x;
    let target_x = if to.width > 1 {
        if source_x > to.center_x {
            to.left + to.width - 2
        } else {
            to.left + 1
        }
    } else {
        to.center_x
    };
    let source_top = outside_top_y(&from);
    let target_top = outside_top_y(&to);
    top_departure(b, &from, source_x);
    b.vline(source_x, source_top, rail_y + 1, -1);
    b.add_cell(
        if source_x > target_x { "╮" } else { "╭" },
        source_x,
        rail_y,
    );
    if source_x != target_x {
        let step = if source_x < target_x { 1 } else { -1 };
        let mut x = source_x + step;
        while x != target_x {
            b.add_cell("─", x, rail_y);
            x += step;
        }
    }
    b.add_cell(
        if source_x > target_x { "╭" } else { "╮" },
        target_x,
        rail_y,
    );
    let mut y = rail_y + 1;
    while y < target_top {
        b.add_cell("│", target_x, y);
        y += 1;
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", target_x, target_top);
    } else {
        b.add_arrow(Direction::Down, target_x, target_top);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    let room = (source_x - target_x).abs() - 2;
    let label_x = if mw <= room {
        source_x.min(target_x) + (((source_x - target_x).abs() - mw) / 2).max(1)
    } else {
        target_x + 2
    };
    b.add_label(label_x, rail_y - mh, &t.label);
}

pub(super) fn add_side_parallel(
    b: &mut Builder,
    rail_x: i32,
    target_approach: Option<NotePositionSideApproach>,
) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let start_x = from.left + from.width;
    let start_y = from.center_y;
    let end_y = match target_approach {
        Some(NotePositionSideApproach::Top) => to.top - 2,
        Some(NotePositionSideApproach::Bottom) => to.top + to.height + 1,
        None => to.center_y,
    };
    let step: i32 = if start_y <= end_y { 1 } else { -1 };
    right_departure(b, &from);
    b.hline(start_x, rail_x - 1, start_y, 1);
    b.add_cell(if step == 1 { "╮" } else { "╯" }, rail_x, start_y);
    let mut y = start_y + step;
    while y != end_y {
        b.add_cell("│", rail_x, y);
        y += step;
    }
    b.add_cell(if step == 1 { "╯" } else { "╮" }, rail_x, end_y);
    if let Some(ap) = target_approach {
        let target_x = inner_connector_x(&to, from.center_x);
        let mut x = rail_x - 1;
        while x > target_x {
            b.add_cell("─", x, end_y);
            x -= 1;
        }
        b.add_cell(
            if ap == NotePositionSideApproach::Top {
                "╭"
            } else {
                "╰"
            },
            target_x,
            end_y,
        );
        b.add_arrow(
            if ap == NotePositionSideApproach::Top {
                Direction::Down
            } else {
                Direction::Up
            },
            target_x,
            if ap == NotePositionSideApproach::Top {
                end_y + 1
            } else {
                end_y - 1
            },
        );
        if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
            b.add_point(to.left, to.top);
        }
        if !t.label.is_empty() {
            let (_, _, mh) = measure_state_transition_label(&t.label);
            b.add_label(
                rail_x + 2,
                ((start_y + to.center_y - mh + 1) / 2).max(0),
                &t.label,
            );
        }
        return;
    }
    let end_x = to.left + to.width;
    let mut x = rail_x - 1;
    while x > end_x {
        b.add_cell("─", x, end_y);
        x -= 1;
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("─", end_x, end_y);
    } else {
        b.add_arrow(Direction::Left, end_x, end_y);
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if !t.label.is_empty() {
        let (_, _, mh) = measure_state_transition_label(&t.label);
        b.add_label(
            rail_x + 2,
            ((start_y + end_y - mh + 1) / 2).max(0),
            &t.label,
        );
    }
}

pub(super) fn add_vertical_elbow(b: &mut Builder, has_reverse: bool, offset_connector: bool) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let top_to_bottom = from.center_y < to.center_y;
    let offset = if offset_connector {
        if top_to_bottom { -2 } else { 2 }
    } else {
        0
    };
    let start_x = inner_connector_x(&from, from.center_x + offset);
    let end_x = inner_connector_x(&to, to.center_x + offset);
    let start_y = if top_to_bottom {
        from.top + from.height
    } else {
        from.top - 1
    };
    let end_y = if top_to_bottom {
        to.top - 1
    } else {
        to.top + to.height
    };
    let vstep: i32 = if top_to_bottom { 1 } else { -1 };
    if top_to_bottom {
        bottom_departure(b, &from, start_x);
    } else {
        top_departure(b, &from, start_x);
    }
    let avail = ((end_y - start_y).abs() - 1).max(0);
    let bend_y = if start_x == end_x {
        end_y
    } else if top_to_bottom {
        end_y - vstep * 2.min(avail)
    } else {
        start_y
    };
    let target_len = (end_y - bend_y).abs();
    let has_target_approach = target_len > 0;
    if start_y != bend_y {
        b.vline(start_x, start_y, bend_y - vstep, vstep);
    }
    if start_x != end_x {
        let hstep: i32 = if start_x < end_x { 1 } else { -1 };
        b.add_cell(
            if top_to_bottom {
                if start_x < end_x { "╰" } else { "╯" }
            } else if start_x < end_x {
                "╭"
            } else {
                "╮"
            },
            start_x,
            bend_y,
        );
        let mut x = start_x + hstep;
        while x != end_x {
            b.add_cell("─", x, bend_y);
            x += hstep;
        }
        if has_target_approach {
            b.add_cell(
                if top_to_bottom {
                    if start_x < end_x { "╮" } else { "╭" }
                } else if start_x < end_x {
                    "╯"
                } else {
                    "╰"
                },
                end_x,
                bend_y,
            );
            for dist in 1..target_len {
                b.add_cell("│", end_x, bend_y + vstep * dist);
            }
        }
    }
    if b.route.base.target_is_hidden_marker {
        let ch = if has_target_approach || start_x == end_x {
            "│"
        } else if top_to_bottom {
            "┬"
        } else {
            "┴"
        };
        b.add_cell(ch, end_x, end_y);
    } else {
        b.add_arrow(
            if top_to_bottom {
                Direction::Down
            } else {
                Direction::Up
            },
            end_x,
            end_y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if t.label.is_empty() {
        return;
    }
    let (_, mw, mh) = measure_state_transition_label(&t.label);
    if top_to_bottom {
        let left_label_x = start_x - mw - 2;
        let label_x = if from.width == 1 && (end_x - start_x).abs() >= mw + 2 {
            start_x.min(end_x) + ((end_x - start_x).abs() - mw) / 2
        } else if has_reverse || end_x < start_x {
            if left_label_x >= 0 {
                left_label_x
            } else {
                start_x + 4
            }
        } else {
            start_x + 2
        };
        b.add_label(
            label_x,
            if has_target_approach {
                (bend_y - mh).max(0)
            } else {
                (start_y + 1).min(end_y)
            },
            &t.label,
        );
    } else {
        let label_x = start_x.min(end_x) + (((end_x - start_x).abs() - mw) / 2).max(1);
        b.add_label(
            if start_x == end_x {
                start_x + 3
            } else {
                label_x
            },
            if has_target_approach {
                (bend_y - mh).max(0)
            } else {
                start_y.max(0)
            },
            &t.label,
        );
    }
}

pub(super) fn add_vertical(b: &mut Builder) {
    let (from, to, t) = (
        b.route.base.from.clone(),
        b.route.base.to.clone(),
        b.route.base.transition.clone(),
    );
    let top_to_bottom = from.center_y <= to.center_y;
    let x = from.center_x;
    let start_y = if top_to_bottom {
        from.top + from.height
    } else {
        from.top - 1
    };
    let end_y = if top_to_bottom {
        to.top - 1
    } else {
        to.top + to.height
    };
    let step: i32 = if top_to_bottom { 1 } else { -1 };
    if top_to_bottom {
        bottom_departure(b, &from, x);
    } else {
        top_departure(b, &from, x);
    }
    if start_y != end_y {
        b.vline(x, start_y, end_y - step, step);
    }
    if b.route.base.target_is_hidden_marker {
        b.add_cell("│", x, end_y);
    } else {
        b.add_arrow(
            if top_to_bottom {
                Direction::Down
            } else {
                Direction::Up
            },
            x,
            end_y,
        );
    }
    if b.route.base.target_is_choice || b.route.base.target_is_hidden_marker {
        b.add_point(to.left, to.top);
    }
    if !t.label.is_empty() {
        b.add_label(x + 2, start_y.min(end_y) + 1, &t.label);
    }
}
