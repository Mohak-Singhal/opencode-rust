use super::*;

pub(crate) fn add_vertical_elbow(b: &mut Builder, has_reverse: bool, offset_connector: bool) {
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
