//! Port of upstream `sequence/parser.ts`.
use super::types::*;
use crate::merman::core::mermaid::{
    first_meaningful_mermaid_line, meaningful_numbered_mermaid_lines, strip_mermaid_quotes,
};
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use std::collections::HashSet;
use std::sync::LazyLock;

fn message_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"^(.+?)\s*(-->>|->>|--x|-x|--\)|-\)|-->|->)([+-]?)\s*(.+?)\s*:\s*(.*)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn note_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^note\s+(over|left\s+of|right\s+of)\s+(.+?)\s*:\s*(.*)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn participant_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^(?:participant|actor)\s+(\S+)(?:\s+as\s+(.+))?$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn activation_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^(activate|deactivate)\s+(.+)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn box_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^box(?:\s+(.+))?$").expect("constant regex pattern is valid")
    });
    &R
}
fn alt_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^alt\s+(.+)$").expect("constant regex pattern is valid")
    });
    &R
}
fn else_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^else(?:\s+(.+))?$").expect("constant regex pattern is valid")
    });
    &R
}
fn loop_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^loop\s+(.+)$").expect("constant regex pattern is valid")
    });
    &R
}
fn autonumber_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^autonumber(?:\s+(\d+)(?:\s+(\d+))?)?$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn bidir_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> =
        LazyLock::new(|| FancyRegex::new(r"<<-{1,2}>>").expect("constant regex pattern is valid"));
    &R
}
fn operator_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"-->>|->>|--x|-x|--\)|-\)|-->|->")
            .expect("constant regex pattern is valid")
    });
    &R
}

const CSS_COLOR_NAMES: [&str; 28] = [
    "black",
    "white",
    "red",
    "green",
    "blue",
    "yellow",
    "cyan",
    "magenta",
    "silver",
    "gray",
    "grey",
    "maroon",
    "olive",
    "lime",
    "aqua",
    "teal",
    "navy",
    "fuchsia",
    "purple",
    "orange",
    "brightblack",
    "brightred",
    "brightgreen",
    "brightblue",
    "brightyellow",
    "brightcyan",
    "brightmagenta",
    "brightwhite",
];

fn err(line: usize, src: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::new(MermaidDiagramKind::Sequence, line, src)
}
fn err_r(line: usize, src: &str, reason: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::with_reason(MermaidDiagramKind::Sequence, line, src, reason)
}

fn arrow_head_for(arrow: &str) -> Option<SequenceArrowHead> {
    if arrow.ends_with('x') {
        Some(SequenceArrowHead::Cross)
    } else if arrow.ends_with(')') {
        Some(SequenceArrowHead::Async)
    } else if arrow.ends_with('>') && !arrow.ends_with(">>") {
        Some(SequenceArrowHead::Open)
    } else {
        None
    }
}

fn is_box_color_token(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    l == "transparent"
        || CSS_COLOR_NAMES.contains(&l.as_str())
        || FancyRegex::new(r"(?i)^#[0-9a-f]{3,8}$")
            .expect("constant regex pattern is valid")
            .is_match(v)
            .unwrap_or(false)
        || FancyRegex::new(r"(?i)^rgba?\(.+\)$")
            .expect("constant regex pattern is valid")
            .is_match(v)
            .unwrap_or(false)
}
fn split_leading_box_token(v: &str) -> (String, String) {
    if FancyRegex::new(r"(?i)^rgba?\(")
        .expect("constant regex pattern is valid")
        .is_match(v)
        .unwrap_or(false)
        && let Some(p) = v.find(')')
    {
        return (v[..=p].to_string(), v[p + 1..].trim().to_string());
    }
    match v.find(|c: char| c.is_whitespace()) {
        Some(p) => (v[..p].to_string(), v[p..].trim().to_string()),
        None => (v.to_string(), String::new()),
    }
}
fn box_label_text(v: Option<&str>) -> String {
    let raw = v.unwrap_or("").trim();
    if (raw.starts_with('"') && raw.ends_with('"'))
        || (raw.starts_with('\'') && raw.ends_with('\''))
    {
        return strip_mermaid_quotes(raw);
    }
    let label = strip_mermaid_quotes(raw);
    if label.is_empty() {
        return label;
    }
    let (tok, rest) = split_leading_box_token(&label);
    if is_box_color_token(&tok) {
        strip_mermaid_quotes(&rest)
    } else {
        label
    }
}
fn add_to_group(group: Option<usize>, groups: &mut [SequenceParticipantGroup], id: &str) {
    if let Some(gi) = group
        && !groups[gi].participant_ids.iter().any(|x| x == id)
    {
        groups[gi].participant_ids.push(id.to_string());
    }
}
fn ensure_participant(parts: &mut Vec<SequenceParticipant>, id: &str, label: &str, replace: bool) {
    if let Some(e) = parts.iter_mut().find(|p| p.id == id) {
        if replace {
            e.label = label.to_string();
        }
    } else {
        parts.push(SequenceParticipant {
            id: id.to_string(),
            label: label.to_string(),
        });
    }
}

pub fn is_mermaid_sequence_diagram(content: &str) -> bool {
    first_meaningful_mermaid_line(content)
        .is_some_and(|l| l.eq_ignore_ascii_case("sequencediagram"))
}

pub fn parse_mermaid_sequence_diagram(
    content: &str,
) -> Result<SequenceDiagram, MermaidSyntaxError> {
    let mut participants: Vec<SequenceParticipant> = Vec::new();
    let mut messages: Vec<SequenceMessage> = Vec::new();
    let mut steps: Vec<SequenceStep> = Vec::new();
    let mut groups: Vec<SequenceParticipantGroup> = Vec::new();
    let mut block_stack: Vec<(&'static str, usize, String)> = Vec::new();
    let mut group_stack: Vec<usize> = Vec::new();
    let mut next_number: Option<i64> = None;
    let mut increment: i64 = 1;

    for source in meaningful_numbered_mermaid_lines(content) {
        let line = &source.text;
        if line.eq_ignore_ascii_case("sequencediagram") {
            continue;
        }
        if bidir_re().is_match(line).unwrap_or(false) {
            return Err(err(source.line_number, line));
        }
        if let Ok(Some(m)) = autonumber_re().captures(line) {
            next_number = Some(
                m.get(1)
                    .map(|g| g.as_str().parse().unwrap_or(1))
                    .unwrap_or(1),
            );
            increment = m
                .get(2)
                .map(|g| g.as_str().parse().unwrap_or(1))
                .unwrap_or(1);
            continue;
        }
        if let Ok(Some(m)) = box_re().captures(line) {
            groups.push(SequenceParticipantGroup {
                label: box_label_text(m.get(1).map(|g| g.as_str())),
                participant_ids: Vec::new(),
            });
            group_stack.push(groups.len() - 1);
            block_stack.push(("box", source.line_number, line.clone()));
            continue;
        }
        if let Ok(Some(m)) = participant_re().captures(line) {
            let id = strip_mermaid_quotes(
                m.get(1)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
            );
            let label = strip_mermaid_quotes(m.get(2).map(|g| g.as_str()).unwrap_or(&id));
            ensure_participant(&mut participants, &id, &label, true);
            add_to_group(group_stack.last().copied(), &mut groups, &id);
            continue;
        }
        if let Ok(Some(m)) = note_re().captures(line) {
            let pos_raw = m
                .get(1)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .to_ascii_lowercase();
            let pos_str = pos_raw.trim_end_matches(" of").trim().to_string();
            let position = match pos_str.as_str() {
                "left" => Some(NotePosition::Left),
                "right" => Some(NotePosition::Right),
                _ => None,
            };
            let over: Vec<String> = m
                .get(2)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .split(',')
                .map(strip_mermaid_quotes)
                .filter(|s| !s.is_empty())
                .collect();
            for p in &over {
                ensure_participant(&mut participants, p, p, false);
            }
            steps.push(SequenceStep::Note(SequenceNote {
                over,
                label: strip_mermaid_quotes(
                    m.get(3)
                        .expect("capture group is mandatory in the pattern")
                        .as_str(),
                ),
                position,
            }));
            continue;
        }
        if let Ok(Some(m)) = activation_re().captures(line) {
            let p = strip_mermaid_quotes(
                m.get(2)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
            );
            ensure_participant(&mut participants, &p, &p, false);
            steps.push(SequenceStep::Activation(SequenceActivation {
                participant: p,
                active: m
                    .get(1)
                    .expect("capture group is mandatory in the pattern")
                    .as_str()
                    .eq_ignore_ascii_case("activate"),
            }));
            continue;
        }
        if let Ok(Some(m)) = alt_re().captures(line) {
            block_stack.push(("alt", source.line_number, line.clone()));
            steps.push(SequenceStep::Fragment(SequenceFragment {
                kind: FragmentKind::Alt,
                label: strip_mermaid_quotes(
                    m.get(1)
                        .expect("capture group is mandatory in the pattern")
                        .as_str(),
                ),
            }));
            continue;
        }
        if let Ok(Some(m)) = loop_re().captures(line) {
            block_stack.push(("loop", source.line_number, line.clone()));
            steps.push(SequenceStep::Fragment(SequenceFragment {
                kind: FragmentKind::Loop,
                label: strip_mermaid_quotes(
                    m.get(1)
                        .expect("capture group is mandatory in the pattern")
                        .as_str(),
                ),
            }));
            continue;
        }
        if let Ok(Some(m)) = else_re().captures(line) {
            if block_stack.last().map(|b| b.0) != Some("alt") {
                return Err(err_r(
                    source.line_number,
                    line,
                    "Unexpected \"else\" without an open \"alt\" block",
                ));
            }
            steps.push(SequenceStep::Fragment(SequenceFragment {
                kind: FragmentKind::Else,
                label: strip_mermaid_quotes(m.get(1).map(|g| g.as_str()).unwrap_or("")),
            }));
            continue;
        }
        if line.eq_ignore_ascii_case("end") {
            let Some((kind, _, _)) = block_stack.pop() else {
                return Err(err_r(
                    source.line_number,
                    line,
                    "Unexpected \"end\" without an open block",
                ));
            };
            if kind == "box" {
                group_stack.pop();
                continue;
            }
            // Upstream stores the ended block kind as the end fragment label ("alt"/"loop").
            steps.push(SequenceStep::Fragment(SequenceFragment {
                kind: FragmentKind::End,
                label: kind.to_string(),
            }));
            continue;
        }
        if let Ok(Some(m)) = message_re().captures(line) {
            let from = strip_mermaid_quotes(
                m.get(1)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
            );
            let arrow = m
                .get(2)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .to_string();
            let marker = m
                .get(3)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .to_string();
            let to = strip_mermaid_quotes(
                m.get(4)
                    .expect("capture group is mandatory in the pattern")
                    .as_str(),
            );
            if operator_re().is_match(&from).unwrap_or(false)
                || operator_re().is_match(&to).unwrap_or(false)
            {
                return Err(err(source.line_number, line));
            }
            let mut message = SequenceMessage {
                from: from.clone(),
                to: to.clone(),
                label: strip_mermaid_quotes(
                    m.get(5)
                        .expect("capture group is mandatory in the pattern")
                        .as_str(),
                ),
                style: if arrow.starts_with("--") {
                    SequenceMessageStyle::Dashed
                } else {
                    SequenceMessageStyle::Solid
                },
                head: arrow_head_for(&arrow),
                number: None,
                activate: None,
                deactivate: None,
            };
            let active_group = group_stack.last().copied();
            ensure_participant(&mut participants, &from, &from, false);
            ensure_participant(&mut participants, &to, &to, false);
            add_to_group(active_group, &mut groups, &from);
            add_to_group(active_group, &mut groups, &to);
            if let Some(n) = next_number {
                message.number = Some(n);
                next_number = Some(n + increment);
            }
            if marker == "+" {
                message.activate = Some(to.clone());
            } else if marker == "-" {
                message.deactivate = Some(from.clone());
            }
            messages.push(message.clone());
            steps.push(SequenceStep::Message(message));
            continue;
        }
        return Err(err(source.line_number, line));
    }
    if let Some((kind, line_no, src)) = block_stack.last() {
        return Err(err_r(
            *line_no,
            src,
            &format!("Unclosed {kind} block; expected \"end\""),
        ));
    }
    let _ = HashSet::<String>::new();
    Ok(SequenceDiagram {
        participants,
        messages,
        steps,
        groups,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_participants_messages() {
        let d = parse_mermaid_sequence_diagram("sequenceDiagram\n  participant B as Browser\n  participant S as Server\n  B->>S: GET /\n  S-->>B: 401 WWW-Auth").unwrap();
        assert_eq!(
            d.participants,
            vec![
                SequenceParticipant {
                    id: "B".into(),
                    label: "Browser".into()
                },
                SequenceParticipant {
                    id: "S".into(),
                    label: "Server".into()
                }
            ]
        );
        assert_eq!(d.messages.len(), 2);
        assert_eq!(d.messages[0].style, SequenceMessageStyle::Solid);
        assert_eq!(d.messages[1].style, SequenceMessageStyle::Dashed);
    }
    #[test]
    fn decodes_entities() {
        let d = parse_mermaid_sequence_diagram("sequenceDiagram\n  participant A as Worker &amp; signer\n  participant B\n  A->>B: ack &lt;3s\n  Note over A,B: result &#8805; 1").unwrap();
        assert_eq!(d.participants[0].label, "Worker & signer");
        assert_eq!(d.messages[0].label, "ack <3s");
        assert!(
            d.steps
                .iter()
                .any(|s| matches!(s, SequenceStep::Note(n) if n.label=="result ≥ 1"))
        );
    }
    #[test]
    fn detects() {
        assert!(is_mermaid_sequence_diagram("sequenceDiagram\n A->>B: x"));
        assert!(!is_mermaid_sequence_diagram("flowchart LR\n A-->B"));
    }
}
