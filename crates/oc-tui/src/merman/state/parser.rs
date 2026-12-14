//! Port of upstream `state/parser.ts`.
use super::endpoint::{
    normalize_state_diagram_endpoint, state_diagram_end_marker_id, state_diagram_start_marker_id,
};
use super::types::*;
use crate::merman::core::mermaid::{
    decode_mermaid_text, first_meaningful_mermaid_line, numbered_mermaid_lines,
};
use crate::merman::core::text_lines::split_diagram_lines;
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use indexmap::IndexMap;
use std::collections::HashSet;
use std::sync::LazyLock;

const DEFAULT_DIRECTION: StateDirection = StateDirection::Lr;

fn state_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r#"(?i)^state\s+"([^"]+)"\s+as\s+(\S+)$"#)
            .expect("constant regex pattern is valid")
    });
    &R
}
fn composite_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r#"(?i)^state\s+(?:"([^"]+)"\s+as\s+)?(\S+)\s*\{$"#)
            .expect("constant regex pattern is valid")
    });
    &R
}
fn choice_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^state\s+(\S+)\s+<<choice>>$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn transition_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"^(\[\*\]|[^\s:]+)\s*-->\s*(\[\*\]|[^\s:]+)(?:\s*:\s*(.*))?$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn direction_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^direction\s+(TB|TD|BT|LR|RL)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn note_inline_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^note\s+(left|right)\s+of\s+(\S+)\s*:\s*(.*)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn note_start_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^note\s+(left|right)\s+of\s+(\S+)\s*$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn note_end_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^end\s+note$").expect("constant regex pattern is valid")
    });
    &R
}

fn err(line: usize, src: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::new(MermaidDiagramKind::State, line, src)
}
fn err_r(line: usize, src: &str, reason: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::with_reason(MermaidDiagramKind::State, line, src, reason)
}

fn normalize_direction(v: Option<&str>) -> StateDirection {
    v.and_then(StateDirection::from_str_upper)
        .unwrap_or(DEFAULT_DIRECTION)
}
fn is_header(line: &str) -> bool {
    line.eq_ignore_ascii_case("statediagram-v2") || line.eq_ignore_ascii_case("statediagram")
}

fn ensure_state(
    states: &mut IndexMap<String, StateDiagramState>,
    id: &str,
    label: &str,
    kind: StateKind,
    parent_id: Option<&str>,
) {
    if let Some(e) = states.get_mut(id) {
        if e.label == e.id && label != id {
            e.label = label.to_string();
        }
        if parent_id.is_some() && e.parent_id.is_none() {
            e.parent_id = parent_id.map(|s| s.to_string());
        }
        if kind != StateKind::State {
            e.kind = kind;
            e.label = label.to_string();
        }
        return;
    }
    states.insert(
        id.to_string(),
        StateDiagramState {
            id: id.to_string(),
            label: label.to_string(),
            kind,
            parent_id: parent_id.map(|s| s.to_string()),
        },
    );
}

fn resolve_endpoint(
    id: &str,
    end_marker: bool,
    composites: &HashSet<String>,
    states: &IndexMap<String, StateDiagramState>,
) -> String {
    if !composites.contains(id) {
        return id.to_string();
    }
    let marker = if end_marker {
        state_diagram_end_marker_id(Some(id))
    } else {
        state_diagram_start_marker_id(Some(id))
    };
    if states.contains_key(&marker) {
        marker
    } else {
        id.to_string()
    }
}

pub fn is_mermaid_state_diagram(content: &str) -> bool {
    is_header(
        first_meaningful_mermaid_line(content)
            .as_deref()
            .unwrap_or(""),
    )
}

pub fn parse_mermaid_state_diagram(content: &str) -> Result<StateDiagram, MermaidSyntaxError> {
    let mut states: IndexMap<String, StateDiagramState> = IndexMap::new();
    let mut transitions: Vec<StateTransition> = Vec::new();
    let mut composites: Vec<StateComposite> = Vec::new();
    let mut notes: Vec<StateNote> = Vec::new();
    let mut parent_stack: Vec<(String, usize, String)> = Vec::new();
    let mut pending_note: Option<(String, NotePositionSide, Vec<String>, usize, String)> = None;
    let mut direction = DEFAULT_DIRECTION;

    for source in numbered_mermaid_lines(content) {
        let line = &source.text;
        if let Some((target, position, mut lines_acc, _, _)) = pending_note.take() {
            if note_end_re().is_match(line).unwrap_or(false) {
                let decoded: Vec<String> =
                    lines_acc.iter().map(|l| decode_mermaid_text(l)).collect();
                notes.push(StateNote {
                    target,
                    position,
                    lines: decoded,
                });
            } else {
                if !line.is_empty() || !lines_acc.is_empty() {
                    lines_acc.push(line.clone());
                }
                pending_note = Some((
                    target,
                    position,
                    lines_acc,
                    source.line_number,
                    line.clone(),
                ));
            }
            continue;
        }
        if line.is_empty() || line.starts_with("%%") || is_header(line) {
            continue;
        }
        if line == "}" {
            if parent_stack.is_empty() {
                return Err(err_r(
                    source.line_number,
                    line,
                    "Unexpected \"}\" without an open composite state",
                ));
            }
            parent_stack.pop();
            continue;
        }
        let parent_id = parent_stack.last().map(|(id, _, _)| id.clone());
        if let Ok(Some(m)) = direction_re().captures(line) {
            if !parent_stack.is_empty() {
                return Err(err_r(
                    source.line_number,
                    line,
                    "Composite-local direction is not supported",
                ));
            }
            direction = normalize_direction(m.get(1).map(|g| g.as_str()));
            continue;
        }
        if let Ok(Some(m)) = note_inline_re().captures(line) {
            let position = if m
                .get(1)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .eq_ignore_ascii_case("left")
            {
                NotePositionSide::Left
            } else {
                NotePositionSide::Right
            };
            notes.push(StateNote {
                target: m
                    .get(2)
                    .expect("capture group is mandatory in the pattern")
                    .as_str()
                    .to_string(),
                position,
                lines: split_diagram_lines(&decode_mermaid_text(
                    m.get(3)
                        .expect("capture group is mandatory in the pattern")
                        .as_str()
                        .trim(),
                )),
            });
            continue;
        }
        if let Ok(Some(m)) = note_start_re().captures(line) {
            let position = if m
                .get(1)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .eq_ignore_ascii_case("left")
            {
                NotePositionSide::Left
            } else {
                NotePositionSide::Right
            };
            pending_note = Some((
                m.get(2)
                    .expect("capture group is mandatory in the pattern")
                    .as_str()
                    .to_string(),
                position,
                Vec::new(),
                source.line_number,
                line.clone(),
            ));
            continue;
        }
        if let Ok(Some(m)) = composite_re().captures(line) {
            let id = m
                .get(2)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .to_string();
            let label = decode_mermaid_text(m.get(1).map(|g| g.as_str()).unwrap_or(&id));
            composites.push(StateComposite {
                id: id.clone(),
                label,
                parent_id: parent_id.clone(),
            });
            parent_stack.push((id, source.line_number, line.clone()));
            continue;
        }
        if let Ok(Some(m)) = state_re().captures(line) {
            ensure_state(
                &mut states,
                m.get(2)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
                &decode_mermaid_text(
                    m.get(1)
                        .expect("capture group is mandatory in the pattern")
                        .as_str(),
                ),
                StateKind::State,
                parent_id.as_deref(),
            );
            continue;
        }
        if let Ok(Some(m)) = choice_re().captures(line) {
            ensure_state(
                &mut states,
                m.get(1)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
                "",
                StateKind::Choice,
                parent_id.as_deref(),
            );
            continue;
        }
        if let Ok(Some(m)) = transition_re().captures(line) {
            let raw_from = m
                .get(1)
                .expect("capture group is mandatory in the pattern")
                .as_str();
            let raw_to = m
                .get(2)
                .expect("capture group is mandatory in the pattern")
                .as_str();
            if raw_from.contains("-->") || raw_to.contains("-->") {
                return Err(err(source.line_number, line));
            }
            let from = normalize_state_diagram_endpoint(raw_from, true, parent_id.as_deref());
            let to = normalize_state_diagram_endpoint(raw_to, false, parent_id.as_deref());
            let (fl, fk) = if raw_from == "[*]" {
                ("●", StateKind::Start)
            } else {
                (from.as_str(), StateKind::State)
            };
            let (tl, tk) = if raw_to == "[*]" {
                ("◎", StateKind::End)
            } else {
                (to.as_str(), StateKind::State)
            };
            ensure_state(&mut states, &from.clone(), fl, fk, parent_id.as_deref());
            ensure_state(&mut states, &to.clone(), tl, tk, parent_id.as_deref());
            transitions.push(StateTransition {
                from,
                to,
                label: decode_mermaid_text(m.get(3).map(|g| g.as_str().trim()).unwrap_or("")),
            });
            continue;
        }
        return Err(err(source.line_number, line));
    }
    if let Some((_, _, _, ln, src)) = &pending_note {
        return Err(err_r(*ln, src, "Unclosed note; expected \"end note\""));
    }
    if let Some(lat) = parent_stack.last() {
        return Err(err_r(
            lat.1,
            &lat.2,
            "Unclosed composite state; expected \"}\"",
        ));
    }
    if composites.is_empty() {
        return Ok(StateDiagram {
            direction,
            states: states.into_values().collect(),
            transitions,
            composites,
            notes,
        });
    }
    let composite_ids: HashSet<String> = composites.iter().map(|c| c.id.clone()).collect();
    let resolved: Vec<StateTransition> = transitions
        .iter()
        .map(|t| StateTransition {
            from: resolve_endpoint(&t.from, true, &composite_ids, &states),
            to: resolve_endpoint(&t.to, false, &composite_ids, &states),
            label: t.label.clone(),
        })
        .collect();
    Ok(StateDiagram {
        direction,
        states: states
            .into_values()
            .filter(|s| !composite_ids.contains(&s.id))
            .collect(),
        transitions: resolved,
        composites,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_and_parses() {
        assert!(is_mermaid_state_diagram("stateDiagram-v2\n A --> B"));
        assert!(is_mermaid_state_diagram("stateDiagram\n A --> B"));
        assert!(!is_mermaid_state_diagram("flowchart LR\n A-->B"));
        let d = parse_mermaid_state_diagram("stateDiagram-v2\n  [*] --> Idle: start\n  Idle --> [*]: done\n  state \"Nice Name\" as NN\n  NN --> Idle").unwrap();
        assert_eq!(
            d.states.iter().find(|s| s.id == "__start").unwrap().kind,
            StateKind::Start
        );
        assert_eq!(
            d.states.iter().find(|s| s.id == "__end").unwrap().kind,
            StateKind::End
        );
        assert_eq!(
            d.states.iter().find(|s| s.id == "NN").unwrap().label,
            "Nice Name"
        );
    }
    #[test]
    fn composites_and_notes() {
        let d = parse_mermaid_state_diagram("stateDiagram-v2\n  state Outer {\n    [*] --> Inner\n    note right of Inner : watch out\n  }\n  Outer --> [*]: exit").unwrap();
        assert_eq!(d.composites.len(), 1);
        assert_eq!(d.notes.len(), 1);
        assert_eq!(d.notes[0].lines, vec!["watch out".to_string()]);
        assert!(
            parse_mermaid_state_diagram("stateDiagram-v2\n  state Outer {\n    A --> B\n").is_err()
        );
        assert!(parse_mermaid_state_diagram("stateDiagram-v2\n  }\n").is_err());
    }
}
