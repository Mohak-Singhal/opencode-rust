//! Port of upstream `core/drawing.ts`.
use super::geometry::{DiagramBounds, DiagramPoint, Direction, direction_between, point};
use std::collections::HashSet;

pub type DiagramLineCornerStyle = CornerStyle;
pub type DiagramLineStyle = LineStyle;
pub type DiagramArrowHeadStyle = ArrowHeadStyle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CornerStyle {
    Square,
    Rounded,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStyle {
    Single,
    Heavy,
    Dashed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrowHeadStyle {
    Filled,
    Line,
}

#[derive(Clone, Copy, Debug)]
pub struct BorderCharacters {
    pub top_left: &'static str,
    pub top_right: &'static str,
    pub bottom_left: &'static str,
    pub bottom_right: &'static str,
    pub horizontal: &'static str,
    pub vertical: &'static str,
    pub left_t: &'static str,
    pub right_t: &'static str,
    pub top_t: &'static str,
    pub bottom_t: &'static str,
}
pub const BORDER_SINGLE: BorderCharacters = BorderCharacters {
    top_left: "┌",
    top_right: "┐",
    bottom_left: "└",
    bottom_right: "┘",
    horizontal: "─",
    vertical: "│",
    left_t: "├",
    right_t: "┤",
    top_t: "┬",
    bottom_t: "┴",
};
pub const BORDER_DOUBLE: BorderCharacters = BorderCharacters {
    top_left: "╔",
    top_right: "╗",
    bottom_left: "╚",
    bottom_right: "╝",
    horizontal: "═",
    vertical: "║",
    left_t: "╠",
    right_t: "╣",
    top_t: "╦",
    bottom_t: "╩",
};
pub const BORDER_ROUNDED: BorderCharacters = BorderCharacters {
    top_left: "╭",
    top_right: "╮",
    bottom_left: "╰",
    bottom_right: "╯",
    horizontal: "─",
    vertical: "│",
    left_t: "├",
    right_t: "┤",
    top_t: "┬",
    bottom_t: "┴",
};
pub const BORDER_HEAVY: BorderCharacters = BorderCharacters {
    top_left: "┏",
    top_right: "┓",
    bottom_left: "┗",
    bottom_right: "┛",
    horizontal: "━",
    vertical: "┃",
    left_t: "┣",
    right_t: "┫",
    top_t: "┳",
    bottom_t: "┻",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    Single,
    Rounded,
    Heavy,
    Double,
}
impl BorderStyle {
    pub fn chars(&self) -> BorderCharacters {
        match self {
            Self::Single => BORDER_SINGLE,
            Self::Rounded => BORDER_ROUNDED,
            Self::Heavy => BORDER_HEAVY,
            Self::Double => BORDER_DOUBLE,
        }
    }
    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "single" | "square" => Self::Single,
            "heavy" | "bold" => Self::Heavy,
            _ => Self::Rounded,
        }
    }
}
impl Default for BorderStyle {
    fn default() -> Self {
        Self::Rounded
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DiagramDiamondCharacters {
    pub top_left: &'static str,
    pub top_right: &'static str,
    pub upper_left: &'static str,
    pub upper_left_join: &'static str,
    pub upper_right_join: &'static str,
    pub upper_right: &'static str,
    pub vertical: &'static str,
    pub lower_left: &'static str,
    pub lower_left_join: &'static str,
    pub lower_right_join: &'static str,
    pub lower_right: &'static str,
    pub bottom_left: &'static str,
    pub bottom_right: &'static str,
    pub horizontal: &'static str,
}
pub const DIAGRAM_DIAMOND_CHARS: DiagramDiamondCharacters = DiagramDiamondCharacters {
    top_left: "╭",
    top_right: "╮",
    upper_left: "╭",
    upper_left_join: "╯",
    upper_right_join: "╰",
    upper_right: "╮",
    vertical: "│",
    lower_left: "╰",
    lower_left_join: "╮",
    lower_right_join: "╭",
    lower_right: "╯",
    bottom_left: "╰",
    bottom_right: "╯",
    horizontal: "─",
};
pub fn diagram_diamond_characters_from_border(c: BorderCharacters) -> DiagramDiamondCharacters {
    DiagramDiamondCharacters {
        top_left: c.top_left,
        top_right: c.top_right,
        upper_left: c.top_left,
        upper_left_join: c.bottom_right,
        upper_right_join: c.bottom_left,
        upper_right: c.top_right,
        vertical: c.vertical,
        lower_left: c.bottom_left,
        lower_left_join: c.top_right,
        lower_right_join: c.top_left,
        lower_right: c.bottom_right,
        bottom_left: c.bottom_left,
        bottom_right: c.bottom_right,
        horizontal: c.horizontal,
    }
}

pub const DIAGRAM_ARROW_HEADS: [&str; 8] = ["▶", "◀", "▼", "▲", "→", "←", "↓", "↑"];
pub fn is_arrow_head(ch: &str) -> bool {
    DIAGRAM_ARROW_HEADS.contains(&ch)
}
const HEAVY_GLYPHS: [&str; 11] = ["┏", "┓", "┗", "┛", "━", "┃", "┣", "┫", "┳", "┻", "╋"];

fn line_directions(ch: &str) -> Option<Vec<Direction>> {
    use Direction::*;
    let d: &[Direction] = match ch {
        "─" | "━" => &[Left, Right],
        "│" | "┃" => &[Up, Down],
        "┌" | "╭" | "┏" => &[Right, Down],
        "┐" | "╮" | "┓" => &[Left, Down],
        "└" | "╰" | "┗" => &[Up, Right],
        "┘" | "╯" | "┛" => &[Up, Left],
        "├" | "┣" => &[Up, Down, Right],
        "┤" | "┫" => &[Up, Down, Left],
        "┬" | "┳" => &[Left, Right, Down],
        "┴" | "┻" => &[Left, Right, Up],
        "┼" | "╋" => &[Up, Down, Left, Right],
        _ => return None,
    };
    Some(d.to_vec())
}

pub fn diagram_line_glyph(
    dirs: &HashSet<Direction>,
    corner: CornerStyle,
    style: LineStyle,
) -> &'static str {
    let (up, down, left, right) = (
        dirs.contains(&Direction::Up),
        dirs.contains(&Direction::Down),
        dirs.contains(&Direction::Left),
        dirs.contains(&Direction::Right),
    );
    if style == LineStyle::Heavy {
        let c = BORDER_HEAVY;
        if up && down && left && right {
            return "╋";
        }
        if up && down && right {
            return c.left_t;
        }
        if up && down && left {
            return c.right_t;
        }
        if left && right && down {
            return c.top_t;
        }
        if left && right && up {
            return c.bottom_t;
        }
        if up && right {
            return c.bottom_left;
        }
        if up && left {
            return c.bottom_right;
        }
        if down && right {
            return c.top_left;
        }
        if down && left {
            return c.top_right;
        }
        if up || down {
            return c.vertical;
        }
        return c.horizontal;
    }
    if up && down && left && right {
        return "┼";
    }
    if up && down && right {
        return "├";
    }
    if up && down && left {
        return "┤";
    }
    if left && right && down {
        return "┬";
    }
    if left && right && up {
        return "┴";
    }
    if up && right {
        return if corner == CornerStyle::Rounded {
            "╰"
        } else {
            "└"
        };
    }
    if up && left {
        return if corner == CornerStyle::Rounded {
            "╯"
        } else {
            "┘"
        };
    }
    if down && right {
        return if corner == CornerStyle::Rounded {
            "╭"
        } else {
            "┌"
        };
    }
    if down && left {
        return if corner == CornerStyle::Rounded {
            "╮"
        } else {
            "┐"
        };
    }
    if up || down {
        return "│";
    }
    "─"
}

fn is_heavy(ch: &str) -> bool {
    HEAVY_GLYPHS.contains(&ch)
}
fn segment_glyph(dir: Direction, style: Option<LineStyle>) -> &'static str {
    let s: HashSet<Direction> = if dir == Direction::Left || dir == Direction::Right {
        [Direction::Left, Direction::Right].into_iter().collect()
    } else {
        [Direction::Up, Direction::Down].into_iter().collect()
    };
    diagram_line_glyph(
        &s,
        CornerStyle::Square,
        if style == Some(LineStyle::Heavy) {
            LineStyle::Heavy
        } else {
            LineStyle::Single
        },
    )
}

pub fn merge_diagram_line_glyph(e: &str, i: &str, corner: CornerStyle) -> Option<String> {
    let ed = line_directions(e)?;
    let id = line_directions(i)?;
    let mut s: HashSet<Direction> = ed.into_iter().collect();
    s.extend(id);
    Some(
        diagram_line_glyph(
            &s,
            corner,
            if is_heavy(e) && is_heavy(i) {
                LineStyle::Heavy
            } else {
                LineStyle::Single
            },
        )
        .to_string(),
    )
}

pub fn diagram_arrow_head(dir: Direction, style: ArrowHeadStyle) -> &'static str {
    if style == ArrowHeadStyle::Line {
        return match dir {
            Direction::Right => "→",
            Direction::Left => "←",
            Direction::Up => "↑",
            Direction::Down => "↓",
        };
    }
    match dir {
        Direction::Right => "▶",
        Direction::Left => "◀",
        Direction::Up => "▲",
        Direction::Down => "▼",
    }
}
pub fn diagram_arrow_head_between(
    f: DiagramPoint,
    t: DiagramPoint,
    style: ArrowHeadStyle,
) -> &'static str {
    match direction_between(f, t) {
        Some(d) => diagram_arrow_head(d, style),
        None => diagram_arrow_head(Direction::Right, style),
    }
}

pub fn draw_diagram_frame<F: FnMut(i32, i32, &str)>(
    b: &DiagramBounds,
    c: BorderCharacters,
    mut set: F,
) {
    set(b.left, b.top, c.top_left);
    set(b.left + b.width - 1, b.top, c.top_right);
    set(b.left, b.top + b.height - 1, c.bottom_left);
    set(b.left + b.width - 1, b.top + b.height - 1, c.bottom_right);
    for x in b.left + 1..b.left + b.width - 1 {
        set(x, b.top, c.horizontal);
        set(x, b.top + b.height - 1, c.horizontal);
    }
    for y in b.top + 1..b.top + b.height - 1 {
        set(b.left, y, c.vertical);
        set(b.left + b.width - 1, y, c.vertical);
    }
}
pub fn fill_diagram_frame_interior<F: FnMut(i32, i32)>(b: &DiagramBounds, mut set: F) {
    for y in b.top + 1..b.top + b.height - 1 {
        for x in b.left + 1..b.left + b.width - 1 {
            set(x, y);
        }
    }
}

pub fn draw_diagram_diamond<F: FnMut(i32, i32, &str)>(
    b: &DiagramBounds,
    mut set: F,
    chars: DiagramDiamondCharacters,
) {
    let (left, right, top, bottom) = (b.left, b.left + b.width - 1, b.top, b.top + b.height - 1);
    let cap_inset = ((b.width - 1) / 2).clamp(1, 2);
    let (cl, cr) = (left + cap_inset, right - cap_inset);
    set(cl, top, chars.top_left);
    for x in cl + 1..cr {
        set(x, top, chars.horizontal);
    }
    set(cr, top, chars.top_right);
    set(left, top + 1, chars.upper_left);
    for x in left + 1..cl {
        set(x, top + 1, chars.horizontal);
    }
    set(cl, top + 1, chars.upper_left_join);
    set(cr, top + 1, chars.upper_right_join);
    for x in cr + 1..right {
        set(x, top + 1, chars.horizontal);
    }
    set(right, top + 1, chars.upper_right);
    for y in top + 2..bottom - 1 {
        set(left, y, chars.vertical);
        set(right, y, chars.vertical);
    }
    set(left, bottom - 1, chars.lower_left);
    for x in left + 1..cl {
        set(x, bottom - 1, chars.horizontal);
    }
    set(cl, bottom - 1, chars.lower_left_join);
    set(cr, bottom - 1, chars.lower_right_join);
    for x in cr + 1..right {
        set(x, bottom - 1, chars.horizontal);
    }
    set(right, bottom - 1, chars.lower_right);
    set(cl, bottom, chars.bottom_left);
    for x in cl + 1..cr {
        set(x, bottom, chars.horizontal);
    }
    set(cr, bottom, chars.bottom_right);
}

pub fn draw_orthogonal_path<F: FnMut(i32, i32, &str)>(
    points: &[DiagramPoint],
    mut set: F,
    corner: CornerStyle,
    line_style: Option<LineStyle>,
) {
    for index in 1..points.len() {
        let (from, to) = (points[index - 1], points[index]);
        let Some(direction) = direction_between(from, to) else {
            continue;
        };
        let glyph = segment_glyph(direction, line_style);
        let mut step = if index == 1 { 0 } else { 1 };
        let dashed = line_style == Some(LineStyle::Dashed);
        let (dx, dy) = match direction {
            Direction::Right => (1, 0),
            Direction::Left => (-1, 0),
            Direction::Down => (0, 1),
            Direction::Up => (0, -1),
        };
        let mut cursor = if index == 1 {
            from
        } else {
            point(from.x + dx, from.y + dy)
        };
        while cursor != to {
            if !dashed || step % 2 == 0 {
                set(cursor.x, cursor.y, glyph);
            }
            step += 1;
            cursor = point(cursor.x + dx, cursor.y + dy);
        }
    }
    if points.len() >= 3 {
        for index in 1..points.len() - 1 {
            let mut dirs = HashSet::new();
            if let Some(d) = direction_between(points[index], points[index - 1]) {
                dirs.insert(d);
            }
            if let Some(d) = direction_between(points[index], points[index + 1]) {
                dirs.insert(d);
            }
            set(
                points[index].x,
                points[index].y,
                diagram_line_glyph(
                    &dirs,
                    corner,
                    if line_style == Some(LineStyle::Heavy) {
                        LineStyle::Heavy
                    } else {
                        LineStyle::Single
                    },
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions};
    use crate::merman::core::geometry::diagram_bounds_from_rect;
    fn trim(c: &DiagramCanvas<&str, ()>) -> String {
        c.to_string_with(DiagramCanvasTextOptions {
            trim_top: false,
            trim_bottom: true,
        })
    }
    #[test]
    fn merges() {
        assert_eq!(
            merge_diagram_line_glyph("─", "│", CornerStyle::Square).as_deref(),
            Some("┼")
        );
        assert_eq!(
            merge_diagram_line_glyph("─", "│", CornerStyle::Rounded).as_deref(),
            Some("┼")
        );
        assert_eq!(
            merge_diagram_line_glyph("─", "╭", CornerStyle::Rounded).as_deref(),
            Some("┬")
        );
        assert_eq!(
            merge_diagram_line_glyph("a", "│", CornerStyle::Square),
            None
        );
    }
    #[test]
    fn frames() {
        let mut c = DiagramCanvas::<&str, ()>::new(8, 4).unwrap();
        let b = diagram_bounds_from_rect(1, 0, 6, 4);
        draw_diagram_frame(&b, BORDER_ROUNDED, |x, y, ch| {
            c.set_cell(x, y, ch, Some("frame"), ())
        });
        assert_eq!(trim(&c), " ╭────╮\n │    │\n │    │\n ╰────╯");
    }
    #[test]
    fn diamonds() {
        let mut c = DiagramCanvas::<&str, ()>::new(9, 5).unwrap();
        let b = diagram_bounds_from_rect(0, 0, 9, 5);
        draw_diagram_diamond(
            &b,
            |x, y, ch| c.set_cell(x, y, ch, Some("frame"), ()),
            DIAGRAM_DIAMOND_CHARS,
        );
        assert_eq!(
            trim(&c),
            "  ╭───╮\n╭─╯   ╰─╮\n│       │\n╰─╮   ╭─╯\n  ╰───╯"
        );
    }
    #[test]
    fn orthogonal() {
        let mut c = DiagramCanvas::<&str, ()>::new(7, 4).unwrap();
        draw_orthogonal_path(
            &[point(0, 0), point(3, 0), point(3, 2), point(6, 2)],
            |x, y, ch| c.set_cell(x, y, ch, Some("edge"), ()),
            CornerStyle::Rounded,
            None,
        );
        assert_eq!(trim(&c), "───╮\n   │\n   ╰──");
        let mut h = DiagramCanvas::<&str, ()>::new(7, 4).unwrap();
        draw_orthogonal_path(
            &[point(0, 0), point(3, 0), point(3, 2), point(6, 2)],
            |x, y, ch| h.set_cell(x, y, ch, Some("edge"), ()),
            CornerStyle::Square,
            Some(LineStyle::Heavy),
        );
        assert_eq!(trim(&h), "━━━┓\n   ┃\n   ┗━━");
        let mut d = DiagramCanvas::<&str, ()>::new(9, 1).unwrap();
        draw_orthogonal_path(
            &[point(0, 0), point(8, 0)],
            |x, y, ch| d.set_cell(x, y, ch, Some("edge"), ()),
            CornerStyle::Square,
            Some(LineStyle::Dashed),
        );
        assert_eq!(d.to_string_default(), "─ ─ ─ ─");
    }
    #[test]
    fn arrows() {
        assert_eq!(
            diagram_arrow_head(Direction::Right, ArrowHeadStyle::Filled),
            "▶"
        );
        assert_eq!(
            diagram_arrow_head(Direction::Left, ArrowHeadStyle::Line),
            "←"
        );
    }
}
