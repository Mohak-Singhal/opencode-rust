//! Port of upstream `gantt/drawing.ts`.
#[cfg(test)]
use super::parser::utc_ms;
use super::render_grid::GanttGrid;
use super::types::{
    GanttCellStyle, GanttDiagram, GanttDiagramRenderOptions, GanttEndpoints, GanttEntry,
    GanttLabelLayout, GanttLineStyle, GanttRenderStyle, GanttSections, GanttTask, GanttTrack,
    GanttTrackTone,
};
use crate::merman::core::canvas::DiagramCanvas;
use crate::merman::core::text::diagram_text_width;

const LABEL_GAP: i32 = 2;
const MIN_CHART_WIDTH: i32 = 24;
const MAX_CHART_WIDTH: i32 = 64;

pub fn draw_gantt_diagram_grid(
    diagram: &GanttDiagram,
    options: &GanttDiagramRenderOptions,
) -> Result<GanttGrid, crate::merman::core::canvas::DiagramCanvasSizeError> {
    if diagram.entries.is_empty() {
        return DiagramCanvas::new(0, 0);
    }
    let label_layout = options.labels.unwrap_or(GanttLabelLayout::Left);
    let labels: Vec<String> = (0..diagram.entries.len())
        .map(|i| entry_label(diagram, i, label_layout))
        .collect();
    let label_width = labels
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0);
    let mut entry_rows: Vec<i32> = Vec::new();
    let mut body_height: i32 = 0;
    for (index, entry) in diagram.entries.iter().enumerate() {
        if options.sections.unwrap_or(GanttSections::Spaced) == GanttSections::Spaced
            && matches!(entry, GanttEntry::Section(_))
            && index > 0
        {
            body_height += 1;
        }
        entry_rows.push(body_height);
        body_height += 1;
    }
    if diagram.tasks.is_empty() {
        let mut grid = DiagramCanvas::new(label_width, body_height)?;
        for (index, entry) in diagram.entries.iter().enumerate() {
            if let GanttEntry::Section(s) = entry {
                grid.set_text_meta(
                    0,
                    entry_rows[index],
                    &s.label,
                    Some(GanttCellStyle::Section),
                    (),
                );
            }
        }
        return Ok(grid);
    }
    let available = options.layout_max_width.unwrap_or(120) - label_width - LABEL_GAP;
    let chart_width = MIN_CHART_WIDTH.max(MAX_CHART_WIDTH.min(available));
    let minimum = diagram.tasks.iter().map(|t| t.start).min().unwrap_or(0);
    let maximum = diagram.tasks.iter().map(|t| t.end).max().unwrap_or(0);
    let span = (maximum - minimum).max(1);
    let title_height = if diagram.title.is_some() { 2 } else { 0 };
    let axis_height = 2;
    let chart_x = label_width + LABEL_GAP;
    let mut grid = DiagramCanvas::new(
        label_width + LABEL_GAP + chart_width,
        title_height + axis_height + body_height,
    )?;
    if let Some(title) = &diagram.title {
        let x = (chart_x + (chart_width - diagram_text_width(title)) / 2).max(0);
        grid.set_text_meta(x, 0, title, Some(GanttCellStyle::Title), ());
    }
    draw_axis(
        &mut grid,
        chart_x,
        title_height,
        chart_width,
        minimum,
        span,
        &diagram.axis_format,
    );
    for (index, entry) in diagram.entries.iter().enumerate() {
        let y = title_height + axis_height + entry_rows[index];
        match entry {
            GanttEntry::Section(_) => {
                grid.set_text_meta(0, y, &labels[index], Some(GanttCellStyle::Section), ());
            }
            GanttEntry::Task(task) => {
                let label_x = if options.labels.unwrap_or(GanttLabelLayout::Left)
                    == GanttLabelLayout::Right
                {
                    label_width - diagram_text_width(&labels[index])
                } else {
                    0
                };
                grid.set_text_meta(
                    label_x,
                    y,
                    &labels[index],
                    Some(task.state.cell_style()),
                    (),
                );
                draw_task(
                    &mut grid,
                    task,
                    chart_x,
                    y,
                    chart_width,
                    minimum,
                    span,
                    options,
                );
            }
        }
    }
    Ok(grid)
}

fn draw_axis(
    grid: &mut GanttGrid,
    x: i32,
    y: i32,
    width: i32,
    minimum: i64,
    span: i64,
    format: &str,
) {
    for offset in 0..width {
        grid.set_cell(x + offset, y + 1, "─", Some(GanttCellStyle::Axis), ());
    }
    let step = tick_step(span);
    let mut ticks: Vec<i64> = Vec::new();
    let mut value = ((minimum as f64 / step as f64).ceil() as i64) * step;
    while value <= minimum + span {
        ticks.push(value);
        value += step;
    }
    if ticks.is_empty() {
        ticks.push(minimum);
        ticks.push(minimum + span);
    }
    for value in ticks {
        let offset = (((value - minimum) as f64 / span as f64) * (width - 1) as f64).round() as i32;
        let label = format_time(value, format);
        let label_x = x.max(
            (x + width - diagram_text_width(&label))
                .min(x + offset - diagram_text_width(&label) / 2),
        );
        grid.set_text_meta(label_x, y, &label, Some(GanttCellStyle::Axis), ());
        grid.set_cell(x + offset, y + 1, "┬", Some(GanttCellStyle::Axis), ());
    }
}

fn tick_step(span: i64) -> i64 {
    const STEPS: [i64; 15] = [
        1_000,
        5_000,
        10_000,
        30_000,
        60_000,
        300_000,
        900_000,
        3_600_000,
        21_600_000,
        43_200_000,
        86_400_000,
        172_800_000,
        604_800_000,
        2_592_000_000,
        31_536_000_000,
    ];
    STEPS
        .iter()
        .copied()
        .find(|s| *s as f64 >= span as f64 / 4.0)
        .unwrap_or(*STEPS.last().unwrap())
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
fn draw_task(
    grid: &mut GanttGrid,
    task: &GanttTask,
    x: i32,
    y: i32,
    width: i32,
    minimum: i64,
    span: i64,
    options: &GanttDiagramRenderOptions,
) {
    let style = options.style.unwrap_or(GanttRenderStyle::Track);
    let glyph = line_glyph(options.line.unwrap_or(GanttLineStyle::Thin));
    let state_style = task.state.cell_style();
    let start = (((task.start - minimum) as f64 / span as f64) * (width - 1) as f64).round() as i32;
    let end = (((task.end - minimum) as f64 / span as f64) * (width - 1) as f64).round() as i32;
    if task.state == super::types::GanttTaskState::Milestone || start == end {
        grid.set_cell(x + start, y, "◆", Some(state_style), ());
        return;
    }
    if style == GanttRenderStyle::Track {
        for offset in 0..width {
            let ch = if options.track.unwrap_or(GanttTrack::Line) == GanttTrack::Line {
                glyph
            } else {
                "·"
            };
            grid.set_cell(x + offset, y, ch, Some(track_cell_style(options)), ());
        }
    }
    let bar = if style == GanttRenderStyle::Block {
        "█"
    } else {
        glyph
    };
    for offset in start..=end {
        grid.set_cell(x + offset, y, bar, Some(state_style), ());
    }
    if style == GanttRenderStyle::Block {
        return;
    }
    if style == GanttRenderStyle::Capsule || style == GanttRenderStyle::Track {
        if style == GanttRenderStyle::Track {
            if options.endpoints.unwrap_or(GanttEndpoints::Plain) == GanttEndpoints::Points {
                grid.set_cell(x + start, y, "●", Some(track_cell_style(options)), ());
                grid.set_cell(x + end, y, "●", Some(track_cell_style(options)), ());
            }
            return;
        }
        let (cs, ce) = cap_glyphs(options.line.unwrap_or(GanttLineStyle::Thin));
        grid.set_cell(x + start, y, cs, Some(state_style), ());
        grid.set_cell(x + end, y, ce, Some(state_style), ());
        return;
    }
    if style == GanttRenderStyle::Points {
        grid.set_cell(x + start, y, "●", Some(state_style), ());
        grid.set_cell(x + end, y, "●", Some(state_style), ());
        return;
    }
    grid.set_cell(x + start, y, "┣", Some(state_style), ());
    grid.set_cell(x + end, y, "┫", Some(state_style), ());
}

fn entry_label(diagram: &GanttDiagram, index: usize, layout: GanttLabelLayout) -> String {
    match &diagram.entries[index] {
        GanttEntry::Section(s) => s.label.clone(),
        GanttEntry::Task(t) => {
            if layout != GanttLabelLayout::Tree {
                return t.label.clone();
            }
            let last = !matches!(diagram.entries.get(index + 1), Some(GanttEntry::Task(_)));
            format!("  {}─ {}", if last { "└" } else { "├" }, t.label)
        }
    }
}

fn line_glyph(l: GanttLineStyle) -> &'static str {
    match l {
        GanttLineStyle::Thin => "─",
        GanttLineStyle::Double => "═",
        GanttLineStyle::Dashed => "╌",
        GanttLineStyle::Heavy => "━",
    }
}
fn cap_glyphs(l: GanttLineStyle) -> (&'static str, &'static str) {
    match l {
        GanttLineStyle::Thin | GanttLineStyle::Dashed => ("╶", "╴"),
        GanttLineStyle::Double => ("╞", "╡"),
        GanttLineStyle::Heavy => ("╺", "╸"),
    }
}
fn track_cell_style(o: &GanttDiagramRenderOptions) -> GanttCellStyle {
    match o.track_tone.unwrap_or(GanttTrackTone::Faint) {
        GanttTrackTone::Medium => GanttCellStyle::TrackMedium,
        GanttTrackTone::Dim => GanttCellStyle::TrackDim,
        GanttTrackTone::Faint => GanttCellStyle::TrackFaint,
    }
}

pub fn format_time(value: i64, format: &str) -> String {
    let (y, mo, d, h, mi, s) = ms_to_utc(value);
    let mut out = format.to_string();
    let parts: [(&str, String); 6] = [
        ("%Y", y.to_string()),
        ("%m", format!("{mo:02}")),
        ("%d", format!("{d:02}")),
        ("%H", format!("{h:02}")),
        ("%M", format!("{mi:02}")),
        ("%S", format!("{s:02}")),
    ];
    for (tok, rep) in parts {
        out = out.replace(tok, &rep);
    }
    out
}

fn ms_to_utc(ms: i64) -> (i64, i64, i64, i64, i64, i64) {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (h, mi, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // civil-from-days (Hinnant inverse), epoch 1970-01-01
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    (y, mo, d, h, mi, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utc_roundtrip() {
        assert_eq!(
            ms_to_utc(utc_ms(2026, 8, 1, 0, 0, 0)),
            (2026, 8, 1, 0, 0, 0)
        );
        assert_eq!(format_time(0, "%Y-%m-%d"), "1970-01-01");
        assert_eq!(format_time(utc_ms(2026, 8, 3, 0, 0, 0), "%Ss"), "00s");
    }
}
