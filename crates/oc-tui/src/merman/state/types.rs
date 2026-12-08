//! Port of upstream `state/types.ts`.
use crate::merman::core::drawing::BorderStyle;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateDirection {
    Tb,
    Td,
    Bt,
    Lr,
    Rl,
}
impl StateDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tb => "TB",
            Self::Td => "TD",
            Self::Bt => "BT",
            Self::Lr => "LR",
            Self::Rl => "RL",
        }
    }
    pub fn from_str_upper(v: &str) -> Option<Self> {
        match v.to_ascii_uppercase().as_str() {
            "TB" => Some(Self::Tb),
            "TD" => Some(Self::Td),
            "BT" => Some(Self::Bt),
            "LR" => Some(Self::Lr),
            "RL" => Some(Self::Rl),
            _ => None,
        }
    }
    pub fn is_horizontal(&self) -> bool {
        matches!(self, Self::Lr | Self::Rl)
    }
}
pub type StateDiagramDirection = StateDirection;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateArrowHeadStyle {
    Filled,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateKind {
    State,
    Start,
    End,
    Choice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDiagramState {
    pub id: String,
    pub label: String,
    pub kind: StateKind,
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub label: String,
}
pub type StateDiagramTransition = StateTransition;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateComposite {
    pub id: String,
    pub label: String,
    pub parent_id: Option<String>,
}
pub type StateDiagramCompositeState = StateComposite;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotePositionSide {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateNote {
    pub target: String,
    pub position: NotePositionSide,
    pub lines: Vec<String>,
}
pub type StateDiagramNote = StateNote;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDiagram {
    pub direction: StateDirection,
    pub states: Vec<StateDiagramState>,
    pub transitions: Vec<StateTransition>,
    pub composites: Vec<StateComposite>,
    pub notes: Vec<StateNote>,
}

#[derive(Clone, Debug, Default)]
pub struct StateDiagramRenderOptions {
    pub direction: Option<StateDirection>,
    pub border_style: Option<BorderStyle>,
    pub arrow_head_style: Option<StateArrowHeadStyle>,
    pub min_state_gap: Option<i32>,
    pub layout_max_width: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateCellStyle {
    State,
    StateBorder,
    Composite,
    CompositeLabel,
    Transition,
    Label,
    NoteBorder,
    NoteText,
    NoteConnector,
    Start,
    End,
    Choice,
    NoteConnectorRamp(i32),
    StateDepartureRamp(i32),
}
