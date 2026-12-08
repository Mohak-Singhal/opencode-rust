//! Port of upstream `gantt/style.ts`.
use super::types::GanttCellStyle;
use crate::merman::core::color::{DiagramRgb, DiagramRgba, blend_color_some, rgba};

const DEFAULT_THEME_RGB: [(GanttCellStyle, DiagramRgb); 8] = [
    (GanttCellStyle::Title, [228, 239, 232]),
    (GanttCellStyle::Axis, [111, 138, 126]),
    (GanttCellStyle::Section, [154, 184, 169]),
    (GanttCellStyle::Task, [134, 225, 200]),
    (GanttCellStyle::Active, [134, 225, 200]),
    (GanttCellStyle::Critical, [230, 177, 126]),
    (GanttCellStyle::Done, [111, 138, 126]),
    (GanttCellStyle::Milestone, [198, 160, 246]),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct GanttStyleColors {
    pub title: Option<DiagramRgba>,
    pub axis: Option<DiagramRgba>,
    pub section: Option<DiagramRgba>,
    pub task: Option<DiagramRgba>,
    pub active: Option<DiagramRgba>,
    pub critical: Option<DiagramRgba>,
    pub done: Option<DiagramRgba>,
    pub milestone: Option<DiagramRgba>,
    pub background: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedGanttStyleColors {
    pub title: DiagramRgba,
    pub axis: DiagramRgba,
    pub section: DiagramRgba,
    pub task: DiagramRgba,
    pub active: DiagramRgba,
    pub critical: DiagramRgba,
    pub done: DiagramRgba,
    pub milestone: DiagramRgba,
    pub track_medium: DiagramRgba,
    pub track_dim: DiagramRgba,
    pub track_faint: DiagramRgba,
}
impl ResolvedGanttStyleColors {
    pub fn color_for(&self, s: GanttCellStyle) -> DiagramRgba {
        match s {
            GanttCellStyle::Title => self.title,
            GanttCellStyle::Axis => self.axis,
            GanttCellStyle::Section => self.section,
            GanttCellStyle::Task => self.task,
            GanttCellStyle::Active => self.active,
            GanttCellStyle::Critical => self.critical,
            GanttCellStyle::Done => self.done,
            GanttCellStyle::Milestone => self.milestone,
            GanttCellStyle::TrackMedium => self.track_medium,
            GanttCellStyle::TrackDim => self.track_dim,
            GanttCellStyle::TrackFaint => self.track_faint,
        }
    }
}
fn default_for(s: GanttCellStyle) -> DiagramRgba {
    for (c, r) in DEFAULT_THEME_RGB {
        if c == s {
            return rgba(r);
        }
    }
    rgba([0, 0, 0])
}

pub fn resolve_gantt_style_colors(colors: &GanttStyleColors) -> ResolvedGanttStyleColors {
    let axis = colors
        .axis
        .unwrap_or_else(|| default_for(GanttCellStyle::Axis));
    let bg = colors.background.unwrap_or_else(|| rgba([13, 17, 23]));
    ResolvedGanttStyleColors {
        title: colors
            .title
            .unwrap_or_else(|| default_for(GanttCellStyle::Title)),
        axis,
        section: colors
            .section
            .unwrap_or_else(|| default_for(GanttCellStyle::Section)),
        task: colors
            .task
            .unwrap_or_else(|| default_for(GanttCellStyle::Task)),
        active: colors
            .active
            .unwrap_or_else(|| default_for(GanttCellStyle::Active)),
        critical: colors
            .critical
            .unwrap_or_else(|| default_for(GanttCellStyle::Critical)),
        done: colors
            .done
            .unwrap_or_else(|| default_for(GanttCellStyle::Done)),
        milestone: colors
            .milestone
            .unwrap_or_else(|| default_for(GanttCellStyle::Milestone)),
        track_medium: blend_color_some(axis, bg, 0.35),
        track_dim: blend_color_some(axis, bg, 0.55),
        track_faint: blend_color_some(axis, bg, 0.72),
    }
}
