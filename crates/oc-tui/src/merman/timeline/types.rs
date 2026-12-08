//! Port of upstream `timeline/types.ts`.
use crate::merman::core::color::DiagramRgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimelineDirection {
    Td,
    Lr,
}
impl TimelineDirection {
    pub fn from_str_upper(v: &str) -> Option<Self> {
        match v.to_ascii_uppercase().as_str() {
            "TD" => Some(Self::Td),
            "LR" => Some(Self::Lr),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineSection {
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelinePeriod {
    pub period: String,
    pub events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineEntry {
    Section(TimelineSection),
    Period(TimelinePeriod),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineDiagram {
    pub direction: TimelineDirection,
    pub title: Option<String>,
    pub sections: Vec<TimelineSection>,
    pub periods: Vec<TimelinePeriod>,
    pub entries: Vec<TimelineEntry>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineDiagramRenderOptions {
    pub direction: Option<TimelineDirection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimelineCellStyle {
    Title,
    Section,
    Period,
    Spine,
    Event,
    SectionFade(i32),
    PeriodFade(i32),
}

pub const TIMELINE_SECTION_FADE_STYLES: [i32; 3] = [1, 2, 3];
pub const TIMELINE_PERIOD_FADE_STYLES: [i32; 3] = [1, 2, 3];
pub type TimelineRgb = DiagramRgb;
