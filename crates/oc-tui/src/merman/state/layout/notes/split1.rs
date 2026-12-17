use super::*;

pub(crate) fn place_notes(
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
            super::super::super::note::StateDiagramNoteConnector,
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
