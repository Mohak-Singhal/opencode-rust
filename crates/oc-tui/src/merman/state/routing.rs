//! Port of upstream `state/routing.ts` (route plans + render plans).
use super::layout::StateDiagramBoxBounds as BoxBounds;
use super::note::state_diagram_note_connector;
use super::search::{
    StateSearchBudget, StateSearchSpace, create_state_search_space, find_state_manhattan_path,
};
use super::types::*;
use super::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use crate::merman::core::drawing::{BORDER_ROUNDED, CornerStyle, LineStyle, diagram_line_glyph};
use crate::merman::core::geometry::{DiagramPoint, Direction, orthogonal_path_points};
use crate::merman::core::spatial::{
    SpatialIndex, SpatialRole, spatial_path_claim, spatial_rect_claim,
};
use crate::merman::core::text::{diagram_text_width, split_diagram_lines};
use std::collections::{HashMap, HashSet};

mod body_safe;
mod builder;
mod junctions;
mod labels;
mod planning;
mod route_plans;

use body_safe::{body_safe_plan, connection_direction, create_render_plan};
use builder::{
    Builder, ROUNDED, add_bottom_lane, add_horizontal_forward, add_self_transition,
    add_side_parallel, add_top_feedback, add_vertical, add_vertical_elbow,
};
pub use junctions::create_state_transition_junction_plans;
pub use labels::create_state_transition_render_plans;
use planning::{
    FeedbackSide, bottom_approach_x, containing_composites, create_feedback_allocations,
    has_opposing_top_connector, has_vertical_corridor, horizontal_corridor_crosses,
    inner_connector_x, innermost_common_composite, path_claim, rect_claim,
    side_parallel_target_approach, vertical_corridor_crosses,
};
pub use route_plans::create_state_transition_route_plans;

pub type PathPoint = DiagramPoint;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteBase {
    pub transition: StateTransition,
    pub from: BoxBounds,
    pub to: BoxBounds,
    pub target_is_choice: bool,
    pub target_is_hidden_marker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteKind {
    SelfLane {
        lane: i32,
    },
    HorizontalForward {
        left_to_right: bool,
    },
    BottomFeedback {
        rail_y: i32,
        approach_x: i32,
    },
    TopFeedback {
        rail_y: i32,
    },
    BottomParallel {
        rail_y: i32,
        approach_x: i32,
    },
    VerticalElbow {
        has_reverse: bool,
        offset_connector: bool,
    },
    SideParallel {
        rail_x: i32,
        target_approach: Option<NotePositionSideApproach>,
    },
    Vertical,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePositionSideApproach {
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutePlan {
    pub base: RouteBase,
    pub kind: RouteKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderCell {
    Char {
        x: i32,
        y: i32,
        ch: String,
    },
    Arrow {
        x: i32,
        y: i32,
        direction: Direction,
    },
}
impl RenderCell {
    pub fn x(&self) -> i32 {
        match self {
            Self::Char { x, .. } => *x,
            Self::Arrow { x, .. } => *x,
        }
    }
    pub fn y(&self) -> i32 {
        match self {
            Self::Char { y, .. } => *y,
            Self::Arrow { y, .. } => *y,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderLabel {
    pub x: i32,
    pub y: i32,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderPlan {
    pub route: RoutePlan,
    pub cells: Vec<RenderCell>,
    pub path: Vec<PathPoint>,
    pub label: Option<RenderLabel>,
    pub path_repaired: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StateTransitionRenderOptions {
    pub feedback_top_y: Option<i32>,
    pub note_bounds: Vec<super::layout::StateDiagramNoteBounds>,
    pub repair_routes: bool,
    pub search_budget: Option<StateSearchBudget>,
}

#[derive(Clone, Debug)]
pub struct JunctionPlan {
    pub state: StateDiagramState,
    pub bounds: BoxBounds,
    pub connections: HashSet<Direction>,
    pub transitions: Vec<StateTransition>,
    pub is_choice: bool,
}

pub fn measure_state_transition_label(label: &str) -> (Vec<String>, i32, i32) {
    if label.is_empty() {
        return (vec![], 0, 0);
    }
    let lines = split_diagram_lines(label);
    let w = lines
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0);
    let h = lines.len() as i32;
    (lines, w, h)
}
pub fn has_reverse_transition(diagram: &StateDiagram, t: &StateTransition) -> bool {
    diagram
        .transitions
        .iter()
        .any(|o| o.from == t.to && o.to == t.from)
}
fn has_reverse_visible(diagram: &StateVisibleDiagram, t: &StateTransition) -> bool {
    diagram
        .transitions
        .iter()
        .any(|o| o.from == t.to && o.to == t.from)
}
pub fn is_state_horizontal_feedback(
    direction: StateDirection,
    from: &BoxBounds,
    to: &BoxBounds,
) -> bool {
    if direction == StateDirection::Rl {
        to.center_x > from.center_x
    } else {
        to.center_x < from.center_x
    }
}
