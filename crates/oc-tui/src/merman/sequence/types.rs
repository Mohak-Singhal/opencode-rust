//! Port of upstream `sequence/types.ts`.
use crate::merman::core::drawing::BorderStyle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceParticipant {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceParticipantGroup {
    pub label: String,
    pub participant_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SequenceArrowHead {
    Open,
    Cross,
    Async,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SequenceMessageStyle {
    Solid,
    Dashed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceMessage {
    pub from: String,
    pub to: String,
    pub label: String,
    pub style: SequenceMessageStyle,
    pub head: Option<SequenceArrowHead>,
    pub number: Option<i64>,
    pub activate: Option<String>,
    pub deactivate: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotePosition {
    Over,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceNote {
    pub over: Vec<String>,
    pub label: String,
    pub position: Option<NotePosition>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceActivation {
    pub participant: String,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FragmentKind {
    Alt,
    Else,
    Loop,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceFragment {
    pub kind: FragmentKind,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceStep {
    Message(SequenceMessage),
    Note(SequenceNote),
    Activation(SequenceActivation),
    Fragment(SequenceFragment),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceDiagram {
    pub participants: Vec<SequenceParticipant>,
    pub messages: Vec<SequenceMessage>,
    pub steps: Vec<SequenceStep>,
    pub groups: Vec<SequenceParticipantGroup>,
}

#[derive(Clone, Debug, Default)]
pub struct SequenceDiagramRenderOptions {
    pub compact: bool,
    pub min_participant_gap: Option<i32>,
    pub fragment_border_style: Option<BorderStyle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MessageStyleKind {
    Request,
    Response,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SequenceCellStyle {
    Participant,
    Lifeline,
    Group,
    Request,
    Response,
    Fragment,
    FragmentLabel,
    Note,
    NoteBadge,
    RequestFade(i32),
    ResponseFade(i32),
    LifelineRamp(i32),
}
