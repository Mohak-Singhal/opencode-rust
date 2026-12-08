//! Port of upstream `gantt/types.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GanttTaskState {
    Task,
    Active,
    Critical,
    Done,
    Milestone,
}
impl GanttTaskState {
    pub fn cell_style(&self) -> GanttCellStyle {
        match self {
            Self::Task => GanttCellStyle::Task,
            Self::Active => GanttCellStyle::Active,
            Self::Critical => GanttCellStyle::Critical,
            Self::Done => GanttCellStyle::Done,
            Self::Milestone => GanttCellStyle::Milestone,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttSection {
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttTask {
    pub label: String,
    pub id: Option<String>,
    pub section: Option<GanttSection>,
    pub start: i64,
    pub end: i64,
    pub state: GanttTaskState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GanttEntry {
    Section(GanttSection),
    Task(GanttTask),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttDiagram {
    pub title: Option<String>,
    pub date_format: String,
    pub axis_format: String,
    pub tasks: Vec<GanttTask>,
    pub entries: Vec<GanttEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttRenderStyle {
    Rail,
    Block,
    Capsule,
    Points,
    Track,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttLineStyle {
    Heavy,
    Thin,
    Double,
    Dashed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttLabelLayout {
    Right,
    Left,
    Tree,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttTrackTone {
    Medium,
    Dim,
    Faint,
}

#[derive(Clone, Debug, Default)]
pub struct GanttDiagramRenderOptions {
    pub layout_max_width: Option<i32>,
    pub style: Option<GanttRenderStyle>,
    pub track: Option<GanttTrack>,
    pub endpoints: Option<GanttEndpoints>,
    pub line: Option<GanttLineStyle>,
    pub labels: Option<GanttLabelLayout>,
    pub sections: Option<GanttSections>,
    pub track_tone: Option<GanttTrackTone>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttTrack {
    Dots,
    Line,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttEndpoints {
    Plain,
    Points,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttSections {
    Compact,
    Spaced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GanttCellStyle {
    Title,
    Axis,
    Section,
    Task,
    Active,
    Critical,
    Done,
    Milestone,
    TrackMedium,
    TrackDim,
    TrackFaint,
}
