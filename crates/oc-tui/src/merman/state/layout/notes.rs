//! Note connectors and note placement around states.

use super::composites::create_note_bound;
use super::ranks::note_size;
use super::{
    MAX_STRICT_NOTE_PLACEMENTS, StateDiagramBoxBounds, StateDiagramLayout, StateDiagramNoteBounds,
    StateSize,
};
use crate::merman::core::geometry::{DiagramPoint, orthogonal_path_points};
use crate::merman::core::spatial::{
    SpatialIndex, SpatialRole, spatial_path_claim, spatial_rect_claim,
};
use crate::merman::core::text::diagram_text_width;
use crate::merman::state::routing::RenderPlan;
use crate::merman::state::search::{
    StateSearchBudget, StateSearchSpace, create_state_search_space, find_state_manhattan_path,
};
use crate::merman::state::types::{NotePositionSide, StateDiagram, StateNote};
use std::collections::HashSet;

fn find_note_connector(
    search: &StateSearchSpace,
    bounds: &StateDiagramNoteBounds,
    target: &StateDiagramBoxBounds,
    budget: &mut StateSearchBudget,
) -> Option<super::super::note::StateDiagramNoteConnector> {
    let connector_y = (bounds.top + 1).max(target.center_y.min(bounds.top + bounds.height - 2));
    let right = bounds.note.position == NotePositionSide::Right;
    let end = DiagramPoint {
        x: if right {
            bounds.left - 1
        } else {
            bounds.left + bounds.width
        },
        y: connector_y,
    };
    let goal = DiagramPoint {
        x: end.x + if right { -1 } else { 1 },
        y: end.y,
    };
    let target_x = if right {
        target.left + target.width
    } else {
        target.left - 1
    };
    let mut starts: Vec<DiagramPoint> = vec![
        DiagramPoint {
            x: target_x,
            y: target.center_y,
        },
        DiagramPoint {
            x: target_x,
            y: target.top - 1,
        },
        DiagramPoint {
            x: target_x,
            y: target.top + target.height,
        },
    ];
    for off in 0..target.height {
        starts.push(DiagramPoint {
            x: target.left - 1,
            y: target.top + off,
        });
    }
    for off in 0..target.height {
        starts.push(DiagramPoint {
            x: target.left + target.width,
            y: target.top + off,
        });
    }
    for off in 0..target.width {
        starts.push(DiagramPoint {
            x: target.left + off,
            y: target.top - 1,
        });
    }
    for off in 0..target.width {
        starts.push(DiagramPoint {
            x: target.left + off,
            y: target.top + target.height,
        });
    }
    let is_free = |p: DiagramPoint| -> bool {
        p.x >= 0
            && !search.blocked.contains(&format!("{}:{}", p.x, p.y))
            && !(p.x >= bounds.left
                && p.x < bounds.left + bounds.width
                && p.y >= bounds.top
                && p.y < bounds.top + bounds.height)
    };
    if !is_free(end) || !is_free(goal) {
        return None;
    }
    for start in starts.iter().filter(|s| is_free(**s)) {
        let direct1 = vec![
            *start,
            DiagramPoint {
                x: start.x,
                y: goal.y,
            },
            goal,
            end,
        ];
        let direct2 = vec![
            *start,
            DiagramPoint {
                x: goal.x,
                y: start.y,
            },
            goal,
            end,
        ];
        for direct in [direct1, direct2] {
            if orthogonal_path_points(&direct).iter().all(|p| is_free(*p)) {
                return Some(super::super::note::StateDiagramNoteConnector {
                    connector_y,
                    points: direct,
                });
            }
        }
    }
    let margin = 8;
    let expanded = StateSearchSpace {
        blocked: search.blocked.clone(),
        min_x: 0,
        min_y: target.top.min(bounds.top).min(search.min_y) - margin,
        max_x: (target.left + target.width)
            .max(bounds.left + bounds.width)
            .max(search.max_x)
            + margin,
        max_y: (target.top + target.height)
            .max(bounds.top + bounds.height)
            .max(search.max_y)
            + margin,
    };
    let path = find_state_manhattan_path(&starts, goal, &expanded, &expanded, budget, is_free)?;
    let mut pts = path;
    pts.push(end);
    Some(super::super::note::StateDiagramNoteConnector {
        connector_y,
        points: pts,
    })
}

fn rect_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    b: &StateDiagramBoxBounds,
) -> crate::merman::core::spatial::SpatialClaim {
    spatial_rect_claim(id, owner, role, &b.rect()).unwrap_or(
        crate::merman::core::spatial::SpatialClaim {
            id: id.into(),
            owner: owner.into(),
            role,
            spans: vec![],
        },
    )
}
fn path_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    pts: &[DiagramPoint],
) -> crate::merman::core::spatial::SpatialClaim {
    spatial_path_claim(id, owner, role, pts).unwrap_or(crate::merman::core::spatial::SpatialClaim {
        id: id.into(),
        owner: owner.into(),
        role,
        spans: vec![],
    })
}

type NoteConnector = super::super::note::StateDiagramNoteConnector;

fn outside_note_placement(
    space: &SpatialIndex,
    note: &StateNote,
    index: usize,
    target: &StateDiagramBoxBounds,
    size: &StateSize,
) -> Result<(StateDiagramNoteBounds, NoteConnector), String> {
    let o = OutsideNote {
        space,
        note,
        index,
        target,
        size,
        search: create_state_search_space(space, |_| 0),
        owner: format!("note:{index}:outside"),
    };
    let positions = [
        note.position,
        if note.position == NotePositionSide::Left {
            NotePositionSide::Right
        } else {
            NotePositionSide::Left
        },
    ];
    for position in positions {
        if let Some(found) = o.aligned(position) {
            return Ok(found);
        }
        if let Some(found) = o.side_rail(position) {
            return Ok(found);
        }
    }
    for vertical_below in [true, false] {
        if let Some(found) = o.vertical_rail(vertical_below) {
            return Ok(found);
        }
    }
    Err(format!(
        "State {} has no exterior note corridor",
        note.target
    ))
}

/// Search state for placing one note outside the diagram's occupied area.
struct OutsideNote<'a> {
    space: &'a SpatialIndex,
    note: &'a StateNote,
    index: usize,
    target: &'a StateDiagramBoxBounds,
    size: &'a StateSize,
    search: StateSearchSpace,
    owner: String,
}

impl OutsideNote<'_> {
    /// Whether the note body (with clearance 1) and its connector path are free.
    fn free(&self, bound: &StateDiagramNoteBounds, pts: &[DiagramPoint]) -> bool {
        let owner = &self.owner;
        let body = spatial_rect_claim(
            &format!("{owner}:body"),
            owner,
            SpatialRole::Body,
            &bound.rect(),
        );
        let conn = spatial_path_claim(
            &format!("{owner}:connector"),
            owner,
            SpatialRole::Boundary,
            pts,
        );
        let (Ok(body), Ok(conn)) = (body, conn) else {
            return false;
        };
        let pol = crate::merman::core::spatial::SpatialCollisionPolicy {
            clearance: crate::merman::core::spatial::SpatialClearancePolicy::uniform(1),
            ..Default::default()
        };
        self.space.is_free(&body, &pol).unwrap_or(false)
            && self
                .space
                .is_free(&conn, &Default::default())
                .unwrap_or(false)
    }

    /// `bound` with `conn`, when both are free.
    fn accept(
        &self,
        bound: &StateDiagramNoteBounds,
        conn: NoteConnector,
    ) -> Option<(StateDiagramNoteBounds, NoteConnector)> {
        if !self.free(bound, &conn.points) {
            return None;
        }
        let mut b = bound.clone();
        b.connector = Some(conn.clone());
        Some((b, conn))
    }

    /// The note beside the diagram at the target's height, with a straight connector.
    fn aligned(
        &self,
        position: NotePositionSide,
    ) -> Option<(StateDiagramNoteBounds, NoteConnector)> {
        let (target, size, search) = (self.target, self.size, &self.search);
        let mut aligned_note = self.note.clone();
        aligned_note.position = position;
        let aligned = create_note_bound(
            &aligned_note,
            self.index,
            if position == NotePositionSide::Left {
                search.min_x - size.width - 4
            } else {
                search.max_x + 4
            },
            target.center_y - size.height / 2,
            size,
        );
        let aligned_note_x = if position == NotePositionSide::Left {
            aligned.left + aligned.width
        } else {
            aligned.left - 1
        };
        let aligned_cy =
            (aligned.top + 1).max(target.center_y.min(aligned.top + aligned.height - 2));
        let aligned_tx = if position == NotePositionSide::Left {
            target.left - 1
        } else {
            target.left + target.width
        };
        let aligned_conn = NoteConnector {
            connector_y: aligned_cy,
            points: vec![
                DiagramPoint {
                    x: aligned_tx,
                    y: target.center_y,
                },
                DiagramPoint {
                    x: aligned_note_x,
                    y: aligned_cy,
                },
            ],
        };
        self.accept(&aligned, aligned_conn)
    }

    /// The note below the diagram on `position`'s side, reached over a vertical side rail.
    fn side_rail(
        &self,
        position: NotePositionSide,
    ) -> Option<(StateDiagramNoteBounds, NoteConnector)> {
        let (target, size, search) = (self.target, self.size, &self.search);
        let top = search.max_y + 4;
        let rail_x = if position == NotePositionSide::Left {
            search.min_x - 2
        } else {
            search.max_x + 2
        };
        let mut bound_note = self.note.clone();
        bound_note.position = position;
        let bound = create_note_bound(
            &bound_note,
            self.index,
            if position == NotePositionSide::Left {
                rail_x - size.width - 2
            } else {
                rail_x + 3
            },
            top,
            size,
        );
        let note_x = if position == NotePositionSide::Left {
            bound.left + bound.width
        } else {
            bound.left - 1
        };
        let connector_y = bound.top + 1;
        let side_x = if position == NotePositionSide::Left {
            target.left - 1
        } else {
            target.left + target.width
        };
        let mut escapes: Vec<Vec<DiagramPoint>> = Vec::new();
        for y in [target.top, target.center_y, target.top + target.height - 1] {
            escapes.push(vec![
                DiagramPoint { x: side_x, y },
                DiagramPoint { x: rail_x, y },
            ]);
        }
        escapes.push(vec![
            DiagramPoint {
                x: target.center_x,
                y: target.top - 1,
            },
            DiagramPoint {
                x: rail_x,
                y: target.top - 1,
            },
        ]);
        // fix: second escape uses centerX on first leg in upstream (see below replacement)
        escapes.push(vec![
            DiagramPoint {
                x: target.center_x,
                y: target.top + target.height,
            },
            DiagramPoint {
                x: rail_x,
                y: target.top + target.height,
            },
        ]);
        for escape in escapes {
            let mut pts = escape;
            pts.push(DiagramPoint {
                x: rail_x,
                y: connector_y,
            });
            pts.push(DiagramPoint {
                x: note_x,
                y: connector_y,
            });
            let conn = NoteConnector {
                connector_y,
                points: pts,
            };
            if let Some(found) = self.accept(&bound, conn) {
                return Some(found);
            }
        }
        None
    }

    /// The note beside the diagram, reached over a horizontal rail below (or above) it.
    fn vertical_rail(
        &self,
        vertical_below: bool,
    ) -> Option<(StateDiagramNoteBounds, NoteConnector)> {
        let (note, target, size, search) = (self.note, self.target, self.size, &self.search);
        let rail_y = if vertical_below {
            search.max_y + 2
        } else {
            search.min_y - 2
        };
        let bound = create_note_bound(
            note,
            self.index,
            if note.position == NotePositionSide::Left {
                search.min_x - size.width - 4
            } else {
                search.max_x + 4
            },
            if vertical_below {
                rail_y + 2
            } else {
                rail_y - size.height - 2
            },
            size,
        );
        let note_x = if note.position == NotePositionSide::Left {
            bound.left + bound.width
        } else {
            bound.left - 1
        };
        let connector_y = bound.top + 1;
        let target_y = if vertical_below {
            target.top + target.height
        } else {
            target.top - 1
        };
        let mut escapes: Vec<Vec<DiagramPoint>> = Vec::new();
        for x in [target.left, target.center_x, target.left + target.width - 1] {
            escapes.push(vec![
                DiagramPoint { x, y: target_y },
                DiagramPoint { x, y: rail_y },
            ]);
        }
        escapes.push(vec![
            DiagramPoint {
                x: target.left,
                y: target_y,
            },
            DiagramPoint {
                x: target.left - 1,
                y: target_y,
            },
            DiagramPoint {
                x: target.left - 1,
                y: rail_y,
            },
        ]);
        escapes.push(vec![
            DiagramPoint {
                x: target.left + target.width - 1,
                y: target_y,
            },
            DiagramPoint {
                x: target.left + target.width,
                y: target_y,
            },
            DiagramPoint {
                x: target.left + target.width,
                y: rail_y,
            },
        ]);
        for escape in escapes {
            let mut pts = escape;
            pts.push(DiagramPoint {
                x: note_x,
                y: connector_y,
            });
            let conn = NoteConnector {
                connector_y,
                points: pts,
            };
            if let Some(found) = self.accept(&bound, conn) {
                return Some(found);
            }
        }
        None
    }
}

pub(super) fn place_notes(
    diagram: &StateDiagram,
    layout: &mut StateDiagramLayout,
    plans: &[RenderPlan],
    budget: &mut StateSearchBudget,
) -> Result<(), String> {
    if diagram.notes.is_empty() {
        return Ok(());
    }
    let composite_ids: HashSet<String> = diagram.composites.iter().map(|c| c.id.clone()).collect();
    let mut note_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for b in layout.bounds.values() {
        if composite_ids.contains(&b.id) {
            continue;
        }
        note_claims.push(rect_claim(
            &format!("state:{}", b.id),
            &format!("state:{}", b.id),
            SpatialRole::Body,
            b,
        ));
    }
    let mut note_space = SpatialIndex::empty().add(&note_claims)?;
    let mut reserved_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        let src: Vec<DiagramPoint> = plan.path.iter().take(2).cloned().collect();
        let tgt: Vec<DiagramPoint> = plan
            .path
            .iter()
            .skip(plan.path.len().saturating_sub(2))
            .cloned()
            .collect();
        reserved_claims.push(path_claim(
            &format!("transition-terminal:{i}:source"),
            &format!("transition-terminal:{i}:source"),
            SpatialRole::Route,
            &src,
        ));
        reserved_claims.push(path_claim(
            &format!("transition-terminal:{i}:target"),
            &format!("transition-terminal:{i}:target"),
            SpatialRole::Route,
            &tgt,
        ));
    }
    let mut reserved = note_space.add(&reserved_claims)?;
    let mut space_claims: Vec<crate::merman::core::spatial::SpatialClaim> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        space_claims.push(path_claim(
            &format!("transition:{i}"),
            &format!("transition:{i}"),
            SpatialRole::Route,
            &plan.path,
        ));
        if let Some(l) = &plan.label {
            let w = l
                .lines
                .iter()
                .map(|x| diagram_text_width(x))
                .max()
                .unwrap_or(0);
            let bb = StateDiagramBoxBounds::new(
                &format!("transition-label:{i}"),
                l.x,
                l.y,
                w,
                l.lines.len() as i32,
            );
            space_claims.push(rect_claim(
                &format!("transition-label:{i}"),
                &format!("transition-label:{i}"),
                SpatialRole::Label,
                &bb,
            ));
        }
    }
    let mut space = reserved.add(&space_claims)?;
    let mut placed: Vec<StateDiagramNoteBounds> = Vec::new();
    for (index, note) in diagram.notes.iter().enumerate() {
        let Some(target) = layout.bounds.get(&note.target).cloned() else {
            continue;
        };
        let size = note_size(note);
        let gap = 4;
        let base_left = if note.position == NotePositionSide::Right {
            target.left + target.width + gap
        } else {
            target.left - size.width - gap
        };
        let base_top = target.center_y - size.height / 2;
        let mut candidates_tops: Vec<i32> = vec![
            base_top,
            target.top - size.height - 2,
            target.top + target.height + 2,
        ];
        for d in 0..12 {
            candidates_tops.push(base_top - d - 1);
            candidates_tops.push(base_top + d + 1);
        }
        let mut candidate_bounds: Vec<StateDiagramNoteBounds> = Vec::new();
        for outward in 0..5 {
            for top in &candidates_tops {
                candidate_bounds.push(create_note_bound(
                    note,
                    index,
                    base_left
                        + if note.position == NotePositionSide::Right {
                            1
                        } else {
                            -1
                        } * outward
                            * (size.width + 2),
                    *top,
                    &size,
                ));
            }
        }
        let find_placement = |candidate_space: &SpatialIndex,
                              limit: usize,
                              budget: &mut StateSearchBudget|
         -> Option<(
            StateDiagramNoteBounds,
            super::super::note::StateDiagramNoteConnector,
        )> {
            let connector_search = create_state_search_space(candidate_space, |role| {
                if role == SpatialRole::Label { 1 } else { 0 }
            });
            for bound in candidate_bounds.iter().take(limit) {
                if bound.left < 0 {
                    continue;
                }
                let owner = format!("note:{index}");
                let claim = rect_claim(
                    &format!("{owner}:body"),
                    &owner,
                    SpatialRole::Body,
                    &StateDiagramBoxBounds {
                        id: bound.id.clone(),
                        left: bound.left,
                        top: bound.top,
                        width: bound.width,
                        height: bound.height,
                        center_x: bound.center_x,
                        center_y: bound.center_y,
                    },
                );
                let pol = crate::merman::core::spatial::SpatialCollisionPolicy {
                    clearance: crate::merman::core::spatial::SpatialClearancePolicy::uniform(1),
                    ..Default::default()
                };
                if !candidate_space.is_free(&claim, &pol).unwrap_or(false) {
                    continue;
                }
                if let Some(conn) = find_note_connector(&connector_search, bound, &target, budget) {
                    let mut b = bound.clone();
                    b.connector = Some(conn.clone());
                    return Some((b, conn));
                }
            }
            None
        };
        let placement = find_placement(&space, 1, budget)
            .or_else(|| find_placement(&note_space, 1, budget))
            .or_else(|| find_placement(&space, MAX_STRICT_NOTE_PLACEMENTS, budget))
            .or_else(|| find_placement(&reserved, candidate_bounds.len(), budget))
            .or_else(|| outside_note_placement(&note_space, note, index, &target, &size).ok());
        let Some((bound, conn)) = placement else {
            return Err(format!(
                "State {} has no exterior note corridor",
                note.target
            ));
        };
        let owner = format!("note:{index}");
        let claims = [
            rect_claim(
                &format!("{owner}:body"),
                &owner,
                SpatialRole::Body,
                &StateDiagramBoxBounds {
                    id: bound.id.clone(),
                    left: bound.left,
                    top: bound.top,
                    width: bound.width,
                    height: bound.height,
                    center_x: bound.center_x,
                    center_y: bound.center_y,
                },
            ),
            path_claim(
                &format!("{owner}:connector"),
                &owner,
                SpatialRole::Boundary,
                &conn.points,
            ),
        ];
        placed.push(bound);
        note_space = note_space.add(&claims)?;
        reserved = reserved.add(&claims)?;
        space = space.add(&claims)?;
    }
    layout.note_bounds = placed;
    Ok(())
}
