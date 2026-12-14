//! State ranking, the main path, and state and note sizes.

use super::StateSize;
use crate::merman::core::text::{diagram_text_width, measure_diagram_text_box};
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::state::routing::has_reverse_transition;
use crate::merman::state::types::{
    StateDiagram, StateDiagramState, StateKind, StateNote, StateTransition,
};
use std::collections::{HashMap, HashSet};

pub(super) fn compute_ranks(diagram: &StateDiagram) -> indexmap::IndexMap<String, i32> {
    let mut ranks: indexmap::IndexMap<String, i32> = indexmap::IndexMap::new();
    let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
    for t in &diagram.transitions {
        outgoing
            .entry(t.from.clone())
            .or_default()
            .push(t.to.clone());
    }
    let first = diagram
        .states
        .iter()
        .find(|s| s.kind == StateKind::Start)
        .map(|s| s.id.clone())
        .or_else(|| diagram.states.first().map(|s| s.id.clone()));
    let Some(first) = first else { return ranks };
    ranks.insert(first.clone(), 0);
    let mut queue = vec![first];
    let mut qi = 0;
    while qi < queue.len() {
        let id = queue[qi].clone();
        qi += 1;
        let rank = ranks.get(&id).copied().unwrap_or(0);
        for to in outgoing.get(&id).cloned().unwrap_or_default() {
            let nr = rank + 1;
            if ranks.get(&to).copied().unwrap_or(i32::MAX) <= nr {
                continue;
            }
            ranks.insert(to.clone(), nr);
            queue.push(to);
        }
    }
    for s in &diagram.states {
        if !ranks.contains_key(&s.id) {
            let v = ranks.len() as i32;
            ranks.insert(s.id.clone(), v);
        }
    }
    ranks
}

fn outgoing_transitions(diagram: &StateDiagram) -> HashMap<String, Vec<StateTransition>> {
    let mut m: HashMap<String, Vec<StateTransition>> = HashMap::new();
    for t in &diagram.transitions {
        m.entry(t.from.clone()).or_default().push(t.clone());
    }
    m
}
fn reaches(outgoing: &HashMap<String, Vec<StateTransition>>, from: &str, target: &str) -> bool {
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        for t in outgoing.get(&id).cloned().unwrap_or_default() {
            stack.push(t.to);
        }
    }
    false
}
pub(super) fn compute_main_path(diagram: &StateDiagram) -> Vec<String> {
    let outgoing = outgoing_transitions(diagram);
    let by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let start = diagram
        .states
        .iter()
        .find(|s| s.kind == StateKind::Start)
        .map(|s| s.id.clone())
        .or_else(|| diagram.states.first().map(|s| s.id.clone()));
    let Some(start) = start else { return vec![] };
    let mut path = vec![start.clone()];
    let mut visited: HashSet<String> = [start.clone()].into_iter().collect();
    let mut current = start;
    loop {
        let cands: Vec<StateTransition> = outgoing
            .get(&current)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !visited.contains(&t.to))
            .collect();
        if cands.is_empty() {
            break;
        }
        let next = cands
            .iter()
            .find(|t| by_id.get(&t.to).is_some_and(|s| s.kind == StateKind::End))
            .or_else(|| cands.iter().find(|t| !reaches(&outgoing, &t.to, &current)))
            .or_else(|| cands.iter().find(|t| !has_reverse_transition(diagram, t)))
            .or_else(|| {
                cands.iter().find(|t| {
                    let fp = by_id.get(&current).and_then(|s| s.parent_id.clone());
                    let tp = by_id.get(&t.to).and_then(|s| s.parent_id.clone());
                    fp.is_some() && tp.is_some() && fp != tp
                })
            })
            .or_else(|| {
                if cands.len() == 1 {
                    cands.first()
                } else {
                    None
                }
            });
        let Some(next) = next else { break };
        path.push(next.to.clone());
        visited.insert(next.to.clone());
        current = next.to.clone();
    }
    path
}

pub(super) fn state_size(state: &StateDiagramState) -> StateSize {
    if state.kind != StateKind::State {
        return StateSize {
            width: 1,
            height: 1,
            lines: vec![state.label.clone()],
        };
    }
    let m = measure_diagram_text_box(&state.label, 2, 1, None);
    StateSize {
        width: m.width,
        height: m.height,
        lines: m.lines,
    }
}
fn note_lines(note: &StateNote) -> Vec<String> {
    let lines: Vec<String> = note
        .lines
        .iter()
        .flat_map(|l| split_diagram_lines(l))
        .map(|l| l.trim().to_string())
        .collect();
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}
pub(super) fn note_size(note: &StateNote) -> StateSize {
    let lines = note_lines(note);
    let inner = lines
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0)
        .max(1);
    StateSize {
        width: inner + 4,
        height: lines.len() as i32 + 2,
        lines,
    }
}
