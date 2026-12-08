//! Port of upstream `state/visible-model.ts`.
use super::types::*;
use std::collections::HashSet;

pub type StateVisibleTransition = StateTransition;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateVisibleDiagram {
    pub direction: StateDirection,
    pub states: Vec<StateDiagramState>,
    pub transitions: Vec<StateVisibleTransition>,
    pub composites: Vec<StateComposite>,
    pub notes: Vec<StateNote>,
}

pub fn is_hidden_composite_marker(state: Option<&StateDiagramState>) -> bool {
    state.is_some_and(|s| {
        s.parent_id.is_some() && matches!(s.kind, StateKind::Start | StateKind::End)
    })
}

fn compose_label(incoming: &StateTransition, outgoing: &StateTransition) -> String {
    [incoming.label.clone(), outgoing.label.clone()]
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("<br/>")
}

fn collapse_once(
    transitions: &[StateVisibleTransition],
    states_by_id: &std::collections::HashMap<String, StateDiagramState>,
) -> (Vec<StateVisibleTransition>, bool) {
    let hidden: HashSet<String> = states_by_id
        .values()
        .filter(|s| is_hidden_composite_marker(Some(s)))
        .map(|s| s.id.clone())
        .collect();
    if hidden.is_empty() {
        return (transitions.to_vec(), false);
    }
    for marker in &hidden {
        let incoming: Vec<StateTransition> = transitions
            .iter()
            .filter(|t| &t.to == marker && &t.from != marker)
            .cloned()
            .collect();
        let outgoing: Vec<StateTransition> = transitions
            .iter()
            .filter(|t| &t.from == marker && &t.to != marker)
            .cloned()
            .collect();
        if incoming.is_empty() || outgoing.is_empty() {
            continue;
        }
        let skipped: HashSet<usize> = transitions
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                (t.to == *marker && t.from != *marker) || (t.from == *marker && t.to != *marker)
            })
            .map(|(i, _)| i)
            .collect();
        let mut out: Vec<StateTransition> = transitions
            .iter()
            .enumerate()
            .filter(|(i, _)| !skipped.contains(i))
            .map(|(_, t)| t.clone())
            .collect();
        for inc in &incoming {
            for out_t in &outgoing {
                out.push(StateTransition {
                    from: inc.from.clone(),
                    to: out_t.to.clone(),
                    label: compose_label(inc, out_t),
                });
            }
        }
        return (out, true);
    }
    (transitions.to_vec(), false)
}

fn collapse_all(diagram: &StateDiagram) -> Vec<StateVisibleTransition> {
    let by_id: std::collections::HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let mut transitions = diagram.transitions.clone();
    loop {
        let (next, changed) = collapse_once(&transitions, &by_id);
        transitions = next;
        if !changed {
            return transitions;
        }
    }
}

pub fn prepare_visible_state_diagram(diagram: &StateDiagram) -> StateVisibleDiagram {
    let transitions = collapse_all(diagram);
    let by_id: std::collections::HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let mut referenced: HashSet<String> = HashSet::new();
    for t in &transitions {
        if let Some(s) = by_id.get(&t.from)
            && is_hidden_composite_marker(Some(s))
        {
            referenced.insert(s.id.clone());
        }
        if let Some(s) = by_id.get(&t.to)
            && is_hidden_composite_marker(Some(s))
        {
            referenced.insert(s.id.clone());
        }
    }
    StateVisibleDiagram {
        direction: diagram.direction,
        states: diagram
            .states
            .iter()
            .filter(|s| !is_hidden_composite_marker(Some(s)) || referenced.contains(&s.id))
            .cloned()
            .collect(),
        transitions,
        composites: diagram.composites.clone(),
        notes: diagram.notes.clone(),
    }
}
