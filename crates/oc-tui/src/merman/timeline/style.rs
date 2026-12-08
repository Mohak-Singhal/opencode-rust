//! Port of upstream `timeline/style.ts`.
use super::types::TimelineCellStyle;
use crate::merman::core::color::{DiagramRgba, blend_color_some, rgba};

#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineStyleColors {
    pub title: Option<DiagramRgba>,
    pub section: Option<DiagramRgba>,
    pub period: Option<DiagramRgba>,
    pub spine: Option<DiagramRgba>,
    pub event: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedTimelineStyleColors {
    pub title: DiagramRgba,
    pub section: DiagramRgba,
    pub period: DiagramRgba,
    pub spine: DiagramRgba,
    pub event: DiagramRgba,
    pub section_fade: [DiagramRgba; 3],
    pub period_fade: [DiagramRgba; 3],
}
impl ResolvedTimelineStyleColors {
    pub fn color_for(&self, s: TimelineCellStyle) -> DiagramRgba {
        match s {
            TimelineCellStyle::Title => self.title,
            TimelineCellStyle::Section => self.section,
            TimelineCellStyle::Period => self.period,
            TimelineCellStyle::Spine => self.spine,
            TimelineCellStyle::Event => self.event,
            TimelineCellStyle::SectionFade(i) => self.section_fade[(i.clamp(1, 3) - 1) as usize],
            TimelineCellStyle::PeriodFade(i) => self.period_fade[(i.clamp(1, 3) - 1) as usize],
        }
    }
}

pub fn resolve_timeline_style_colors(colors: &TimelineStyleColors) -> ResolvedTimelineStyleColors {
    let section = colors.section.unwrap_or_else(|| rgba([154, 184, 169]));
    let period = colors.period.unwrap_or_else(|| rgba([230, 177, 126]));
    let spine = colors.spine.unwrap_or_else(|| rgba([111, 138, 126]));
    ResolvedTimelineStyleColors {
        title: colors.title.unwrap_or_else(|| rgba([228, 239, 232])),
        section,
        period,
        spine,
        event: colors.event.unwrap_or_else(|| rgba([134, 225, 200])),
        section_fade: [
            blend_color_some(section, spine, 0.5),
            blend_color_some(section, spine, 0.67),
            blend_color_some(section, spine, 0.83),
        ],
        period_fade: [
            blend_color_some(period, spine, 0.5),
            blend_color_some(period, spine, 0.67),
            blend_color_some(period, spine, 0.83),
        ],
    }
}
