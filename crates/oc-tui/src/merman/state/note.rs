//! Port of upstream `state/note.ts`.
use super::types::{NotePositionSide, StateNote};
use crate::merman::core::geometry::DiagramPoint;

#[derive(Clone, Debug)]
pub struct NoteBounds {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_y: i32,
    pub note: StateNote,
    pub connector: Option<StateDiagramNoteConnector>,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TargetBounds {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_y: i32,
}

#[derive(Clone, Debug)]
pub struct StateDiagramNoteConnector {
    pub points: Vec<DiagramPoint>,
    pub connector_y: i32,
}

pub fn state_diagram_note_connector(
    bounds: &NoteBounds,
    target: &TargetBounds,
) -> StateDiagramNoteConnector {
    if let Some(c) = &bounds.connector {
        return c.clone();
    }
    let right = bounds.note.position == NotePositionSide::Right;
    let note_x = if right {
        bounds.left - 1
    } else {
        bounds.left + bounds.width
    };
    let target_x = if right {
        target.left + target.width
    } else {
        target.left - 1
    };
    let target_bottom = target.top + target.height - 1;
    let note_bottom = bounds.top + bounds.height - 1;
    let note_above = note_bottom < target.top;
    let note_below = bounds.top > target_bottom;
    if note_above || note_below {
        let connector_y = bounds.center_y;
        return StateDiagramNoteConnector {
            connector_y,
            points: vec![
                DiagramPoint {
                    x: target_x,
                    y: if note_above {
                        target.top - 1
                    } else {
                        target_bottom + 1
                    },
                },
                DiagramPoint {
                    x: target_x,
                    y: connector_y,
                },
                DiagramPoint {
                    x: note_x,
                    y: connector_y,
                },
            ],
        };
    }
    let connector_y = (bounds.top + 1).max(target.center_y.min(bounds.top + bounds.height - 2));
    StateDiagramNoteConnector {
        connector_y,
        points: vec![
            DiagramPoint {
                x: target_x,
                y: connector_y,
            },
            DiagramPoint {
                x: note_x,
                y: connector_y,
            },
        ],
    }
}
