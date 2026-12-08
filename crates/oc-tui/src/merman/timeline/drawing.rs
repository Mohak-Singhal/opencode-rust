//! Port of upstream `timeline/drawing.ts`.
use super::render_grid::TimelineGrid;
use super::types::{
    TIMELINE_PERIOD_FADE_STYLES, TIMELINE_SECTION_FADE_STYLES, TimelineCellStyle, TimelineDiagram,
    TimelineDiagramRenderOptions, TimelinePeriod,
};
use crate::merman::core::canvas::DiagramCanvas;
use crate::merman::core::text::diagram_text_width;
use crate::merman::core::text_lines::split_diagram_lines;
use std::collections::HashMap;

const JOIN_WIDTH: i32 = 3;
const SPINE_OFFSET: i32 = JOIN_WIDTH + 1;
const EVENT_OFFSET: i32 = 3;

struct PeriodLayout {
    period_lines: Vec<String>,
    event_lines: Vec<Vec<String>>,
    height: i32,
}

pub fn draw_timeline_diagram_grid(
    diagram: &TimelineDiagram,
    _options: &TimelineDiagramRenderOptions,
) -> Result<TimelineGrid, crate::merman::core::canvas::DiagramCanvasSizeError> {
    let mut layouts: HashMap<usize, PeriodLayout> = HashMap::new(); // period entry index -> layout
    let mut left_width = 0i32;
    let mut right_width = 0i32;
    let mut body_height = 0i32;
    for entry in &diagram.entries {
        match entry {
            super::types::TimelineEntry::Section(s) => {
                let lines = split_diagram_lines(&s.label);
                body_height += lines.len() as i32 + 1;
                for l in &lines {
                    left_width = left_width.max(diagram_text_width(l));
                }
            }
            super::types::TimelineEntry::Period(p) => {
                let plines = split_diagram_lines(&p.period);
                let ev_lines: Vec<Vec<String>> =
                    p.events.iter().map(|e| split_diagram_lines(e)).collect();
                let ev_h: i32 = ev_lines.iter().map(|l| l.len() as i32).sum();
                let height = (plines.len() as i32).max(ev_h);
                let idx = layouts.len();
                layouts.insert(
                    idx,
                    PeriodLayout {
                        period_lines: plines.clone(),
                        event_lines: ev_lines.clone(),
                        height,
                    },
                );
                for l in &plines {
                    left_width = left_width.max(diagram_text_width(l));
                }
                for lines in &ev_lines {
                    for l in lines {
                        right_width = right_width.max(diagram_text_width(l));
                    }
                }
                body_height += height + 1;
            }
        }
    }
    let title_lines: Vec<String> = diagram
        .title
        .as_ref()
        .map(|t| split_diagram_lines(t))
        .unwrap_or_default();
    let body_width = if diagram.entries.is_empty() {
        0
    } else {
        left_width + SPINE_OFFSET + EVENT_OFFSET + right_width + 1
    };
    let mut title_width = 0;
    for l in &title_lines {
        title_width = title_width.max(diagram_text_width(l));
    }
    let width = body_width.max(title_width);
    let title_height = if title_lines.is_empty() {
        0
    } else {
        title_lines.len() as i32 + if diagram.entries.is_empty() { 0 } else { 1 }
    };
    if width == 0 {
        return DiagramCanvas::new(0, 0);
    }
    let mut grid = DiagramCanvas::new(width, title_height + body_height)?;
    for (i, line) in title_lines.iter().enumerate() {
        set_text(
            &mut grid,
            (width - diagram_text_width(line)) / 2,
            i as i32,
            line,
            TimelineCellStyle::Title,
        );
    }
    if diagram.entries.is_empty() {
        return Ok(grid);
    }
    let spine_x = left_width + SPINE_OFFSET;
    let mut y = title_height;
    let mut rail_started = false;
    let mut period_counter = 0usize;
    for entry in &diagram.entries {
        match entry {
            super::types::TimelineEntry::Section(s) => {
                let lines = split_diagram_lines(&s.label);
                for (i, line) in lines.iter().enumerate() {
                    set_text(
                        &mut grid,
                        left_width - diagram_text_width(line),
                        y + i as i32,
                        line,
                        TimelineCellStyle::Section,
                    );
                    if i > 0 {
                        set_cell(
                            &mut grid,
                            spine_x,
                            y + i as i32,
                            "│",
                            TimelineCellStyle::Spine,
                        );
                    }
                }
                draw_join(
                    &mut grid,
                    left_width,
                    y,
                    TIMELINE_SECTION_FADE_STYLES
                        .iter()
                        .map(|i| TimelineCellStyle::SectionFade(*i))
                        .collect::<Vec<_>>(),
                );
                set_cell(
                    &mut grid,
                    spine_x,
                    y,
                    if rail_started { "┤" } else { "┐" },
                    TimelineCellStyle::Spine,
                );
                set_cell(
                    &mut grid,
                    spine_x,
                    y + lines.len() as i32,
                    "│",
                    TimelineCellStyle::Spine,
                );
                rail_started = true;
                y += lines.len() as i32 + 1;
            }
            super::types::TimelineEntry::Period(_p) => {
                let layout = &layouts[&period_counter];
                period_counter += 1;
                for row in 0..=layout.height {
                    set_cell(&mut grid, spine_x, y + row, "│", TimelineCellStyle::Spine);
                }
                rail_started = true;
                set_cell(&mut grid, spine_x, y, "●", TimelineCellStyle::Spine);
                for (i, line) in layout.period_lines.iter().enumerate() {
                    set_text(
                        &mut grid,
                        left_width - diagram_text_width(line),
                        y + i as i32,
                        line,
                        TimelineCellStyle::Period,
                    );
                }
                draw_join(
                    &mut grid,
                    left_width,
                    y,
                    TIMELINE_PERIOD_FADE_STYLES
                        .iter()
                        .map(|i| TimelineCellStyle::PeriodFade(*i))
                        .collect::<Vec<_>>(),
                );
                let mut ey = y;
                for lines in &layout.event_lines {
                    for (i, line) in lines.iter().enumerate() {
                        set_text(
                            &mut grid,
                            spine_x + EVENT_OFFSET,
                            ey + i as i32,
                            line,
                            TimelineCellStyle::Event,
                        );
                    }
                    ey += lines.len() as i32;
                }
                y += layout.height + 1;
            }
        }
    }
    Ok(grid)
}

fn draw_join(grid: &mut TimelineGrid, x: i32, y: i32, styles: Vec<TimelineCellStyle>) {
    for (i, s) in styles.iter().enumerate() {
        set_cell(grid, x + i as i32 + 1, y, "─", *s);
    }
}
fn set_cell(grid: &mut TimelineGrid, x: i32, y: i32, ch: &str, style: TimelineCellStyle) {
    grid.set_cell(x, y, ch, Some(style), ());
}
fn set_text(grid: &mut TimelineGrid, x: i32, y: i32, text: &str, style: TimelineCellStyle) {
    grid.set_text_meta(x, y, text, Some(style), ());
}
