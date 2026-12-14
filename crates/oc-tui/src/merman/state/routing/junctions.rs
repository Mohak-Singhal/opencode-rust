//! Junction plans where transitions share endpoints.

use super::body_safe::connection_direction;
use super::{JunctionPlan, RenderPlan};
use crate::merman::core::geometry::{DiagramPoint, Direction};
use crate::merman::state::layout::StateDiagramBoxBounds as BoxBounds;
use crate::merman::state::types::{StateKind, StateTransition};
use crate::merman::state::visible_model::{StateVisibleDiagram, is_hidden_composite_marker};
use std::collections::HashSet;

pub fn create_state_transition_junction_plans(
    diagram: &StateVisibleDiagram,
    bounds: &indexmap::IndexMap<String, BoxBounds>,
    render_plans: &[RenderPlan],
) -> Vec<JunctionPlan> {
    let mut out = Vec::new();
    for state in &diagram.states {
        let is_choice = state.kind == StateKind::Choice;
        let is_marker = is_hidden_composite_marker(Some(state));
        if !is_choice && !is_marker {
            continue;
        }
        let Some(state_bounds) = bounds.get(&state.id).cloned() else {
            continue;
        };
        let mut connections: HashSet<Direction> = HashSet::new();
        let mut transitions: Vec<StateTransition> = Vec::new();
        for t in &diagram.transitions {
            let plan = render_plans.iter().find(|p| p.route.base.transition == *t);
            let mut connected = false;
            if t.to == state.id {
                if let (Some(j), Some(n)) = (
                    plan.and_then(|p| p.path.last()),
                    plan.and_then(|p| p.path.get(p.path.len().saturating_sub(2))),
                ) {
                    connections.insert(connection_direction(*j, *n));
                }
                connected = true;
            }
            if t.from == state.id {
                if let Some(p) = plan
                    && let Some(n) = p.path.first()
                {
                    connections.insert(connection_direction(
                        DiagramPoint {
                            x: state_bounds.left,
                            y: state_bounds.top,
                        },
                        *n,
                    ));
                }
                connected = true;
            }
            if connected {
                transitions.push(t.clone());
            }
        }
        out.push(JunctionPlan {
            state: state.clone(),
            bounds: state_bounds,
            connections,
            transitions,
            is_choice,
        });
    }
    out
}
