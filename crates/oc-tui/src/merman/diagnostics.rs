//! Port of upstream `diagnostics.ts`.
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MermaidDiagramKind {
    Flowchart,
    Sequence,
    State,
    Timeline,
    GitGraph,
    Gantt,
}
impl MermaidDiagramKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Flowchart => "flowchart",
            Self::Sequence => "sequence",
            Self::State => "state",
            Self::Timeline => "timeline",
            Self::GitGraph => "gitGraph",
            Self::Gantt => "gantt",
        }
    }
}
impl fmt::Display for MermaidDiagramKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MermaidSyntaxError {
    pub kind: MermaidDiagramKind,
    pub line_number: usize,
    pub source_line: String,
    pub reason: String,
}
impl MermaidSyntaxError {
    pub fn new(kind: MermaidDiagramKind, line_number: usize, source_line: &str) -> Self {
        Self {
            kind,
            line_number,
            source_line: source_line.into(),
            reason: "Unsupported syntax".into(),
        }
    }
    pub fn with_reason(
        kind: MermaidDiagramKind,
        line_number: usize,
        source_line: &str,
        reason: &str,
    ) -> Self {
        Self {
            kind,
            line_number,
            source_line: source_line.into(),
            reason: reason.into(),
        }
    }
}
impl fmt::Display for MermaidSyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} in {} diagram at line {}: \"{}\"",
            self.reason, self.kind, self.line_number, self.source_line
        )
    }
}
impl std::error::Error for MermaidSyntaxError {}
