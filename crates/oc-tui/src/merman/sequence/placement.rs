//! Port of upstream `sequence/placement.ts`.
mod bounds;
mod centers;
mod labels;

use super::options::normalize_sequence_min_participant_gap;
use super::types::*;
use std::collections::HashMap;

use bounds::{
    expand_bounds, fragment_bounds_by_step, fragment_frame_bounds, get_diagram_content_bounds,
    get_group_ranges, get_indexes, participant_indexes, resolve_group_bounds,
};
use centers::{resolve_centers, separate_groups};
pub use labels::mermaid_label_lines;
use labels::{
    arrow_head_x, fragment_label_text, get_step_height, inline_message_label, label_lines_width,
    message_label_lines, message_label_text, note_label_lines, participant_header_width,
    self_loop_width_for, vl,
};

const NOTE_HORIZONTAL_PADDING: i32 = 2;
const GROUP_HORIZONTAL_PADDING: i32 = 2;
const FRAGMENT_HORIZONTAL_OVERHANG: i32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SequenceHorizontalBounds {
    pub left_x: i32,
    pub right_x: i32,
}

#[derive(Clone, Debug)]
pub struct SequenceParticipantPlacement {
    pub participant: SequenceParticipant,
    pub center_x: i32,
    pub header_left_x: i32,
    pub header_right_x: i32,
    pub label_lines: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct SequenceGroupPlacement {
    pub label_text: String,
    pub left_x: i32,
    pub right_x: i32,
}
#[derive(Clone, Copy, Debug)]
pub struct SequenceWallPlacement {
    pub bounds: SequenceHorizontalBounds,
    pub start_y: i32,
    pub end_y: i32,
}
#[derive(Clone, Debug)]
pub struct SequenceActivationPlacement {
    pub participant: String,
    pub center_x: i32,
    pub start_y: i32,
    pub end_y: i32,
    pub depth: i32,
}

#[derive(Clone, Debug)]
pub enum SequenceStepPlacement {
    Note {
        note: SequenceNote,
        text_lines: Vec<String>,
        text_x: i32,
        text_y: i32,
    },
    Fragment {
        fragment: SequenceFragment,
        label_text: String,
        bounds: SequenceHorizontalBounds,
        y: i32,
        walls_before: Option<SequenceWallPlacement>,
    },
    Message {
        message: SequenceMessage,
        label_lines: Vec<String>,
        label_x: i32,
        label_y: i32,
        arrow_y: i32,
        from_x: i32,
        to_x: i32,
        left_x: i32,
        right_x: i32,
        head_x: i32,
        direction: i32,
        inline_label: Option<String>,
    },
    SelfMessage {
        message: SequenceMessage,
        label_lines: Vec<String>,
        center_x: i32,
        right_x: i32,
        top_y: i32,
        bottom_y: i32,
    },
}

#[derive(Clone, Debug)]
pub struct SequenceRows {
    pub participant_header_top_y: i32,
    pub participant_header_y: i32,
    pub participant_rule_y: i32,
    pub lifeline_start_y: i32,
    pub lifeline_end_y: i32,
}
#[derive(Clone, Debug)]
pub struct SequencePlacementPlan {
    pub width: i32,
    pub height: i32,
    pub rows: SequenceRows,
    pub participants: Vec<SequenceParticipantPlacement>,
    pub groups: Vec<SequenceGroupPlacement>,
    pub activations: Vec<SequenceActivationPlacement>,
    pub steps: Vec<SequenceStepPlacement>,
}

struct GroupRange {
    group: SequenceParticipantGroup,
    start: i32,
    end: i32,
}

struct ActiveFrame {
    bounds: SequenceHorizontalBounds,
    boundary_y: i32,
}

pub fn create_sequence_placement_plan(
    diagram: &SequenceDiagram,
    options: &SequenceDiagramRenderOptions,
) -> SequencePlacementPlan {
    if diagram.participants.is_empty() {
        return SequencePlacementPlan {
            width: 0,
            height: 0,
            rows: SequenceRows {
                participant_header_top_y: 0,
                participant_header_y: 0,
                participant_rule_y: 0,
                lifeline_start_y: 0,
                lifeline_end_y: 0,
            },
            participants: vec![],
            groups: vec![],
            activations: vec![],
            steps: vec![],
        };
    }
    let idx = participant_indexes(&diagram.participants);
    let compact = options.compact;
    let mut centers = resolve_centers(
        diagram,
        &idx,
        normalize_sequence_min_participant_gap(options.min_participant_gap),
        compact,
    );
    let ranges = get_group_ranges(diagram, &idx);
    centers = separate_groups(diagram, &centers, &idx, &ranges, compact);
    let mut groups = resolve_group_bounds(diagram, &centers, &idx, &ranges, compact);
    let mut content = get_diagram_content_bounds(diagram, &centers, &idx, compact);
    let mut frame_by_step = fragment_bounds_by_step(&centers, &diagram.steps, &idx);
    let frag_bounds = |fb: &HashMap<usize, SequenceHorizontalBounds>| -> SequenceHorizontalBounds {
        let mut r = SequenceHorizontalBounds {
            left_x: 0,
            right_x: 0,
        };
        for b in fb.values() {
            expand_bounds(&mut r, b.left_x, b.right_x);
        }
        r
    };
    let mut fragments = frag_bounds(&frame_by_step);
    let mut left_overflow = groups
        .iter()
        .map(|g| g.left_x)
        .min()
        .unwrap_or(0)
        .min(content.left_x)
        .min(fragments.left_x)
        .min(0);
    if left_overflow < 0 {
        for c in centers.iter_mut() {
            *c -= left_overflow;
        }
        groups = resolve_group_bounds(diagram, &centers, &idx, &ranges, compact);
        content = get_diagram_content_bounds(diagram, &centers, &idx, compact);
        frame_by_step = fragment_bounds_by_step(&centers, &diagram.steps, &idx);
        fragments = frag_bounds(&frame_by_step);
        left_overflow = 0;
        let _ = left_overflow;
    }
    let has_groups = !groups.is_empty();
    let label_height = diagram
        .participants
        .iter()
        .map(|p| mermaid_label_lines(&p.label).len() as i32)
        .max()
        .unwrap_or(1)
        .max(1);
    let header_top_y = if has_groups { 1 } else { 0 };
    let rule_y = header_top_y
        + if compact {
            label_height - 1
        } else {
            label_height
        };
    let lifeline_start = rule_y + 1;
    let step_start = lifeline_start + 1;
    let width = (content.right_x + 1)
        .max(groups.iter().map(|g| g.right_x + 1).max().unwrap_or(0))
        .max(fragments.right_x + 1);
    let base_height = step_start
        + diagram
            .steps
            .iter()
            .map(|s| get_step_height(s, &centers, &idx, compact))
            .sum::<i32>();
    let height = if has_groups {
        (base_height + 1).max(5)
    } else {
        base_height.max(3)
    };
    let lifeline_end = if has_groups { height - 2 } else { height - 1 };
    let participants: Vec<SequenceParticipantPlacement> = diagram
        .participants
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let cx = centers[i];
            let w = participant_header_width(&p.label, compact);
            let hl = cx - w / 2;
            SequenceParticipantPlacement {
                participant: p.clone(),
                center_x: cx,
                header_left_x: hl,
                header_right_x: hl + w - 1,
                label_lines: mermaid_label_lines(&p.label),
            }
        })
        .collect();

    create_sequence_placement_plan_impl(
        diagram,
        options,
        centers,
        groups,
        participants,
        width,
        height,
        SequenceRows {
            participant_header_top_y: header_top_y,
            participant_header_y: header_top_y,
            participant_rule_y: rule_y,
            lifeline_start_y: lifeline_start,
            lifeline_end_y: lifeline_end,
        },
        &idx,
        frame_by_step,
    )
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
fn create_sequence_placement_plan_impl(
    diagram: &SequenceDiagram,
    options: &SequenceDiagramRenderOptions,
    centers: Vec<i32>,
    groups: Vec<SequenceGroupPlacement>,
    participants: Vec<SequenceParticipantPlacement>,
    width: i32,
    height: i32,
    rows: SequenceRows,
    idx: &HashMap<String, i32>,
    frame_by_step: HashMap<usize, SequenceHorizontalBounds>,
) -> SequencePlacementPlan {
    let compact = options.compact;
    let lifeline_end = rows.lifeline_end_y;
    let mut steps: Vec<SequenceStepPlacement> = Vec::new();
    let mut activations: Vec<SequenceActivationPlacement> = Vec::new();
    let mut active_by: HashMap<String, Vec<(i32, i32)>> = HashMap::new();
    let mut last_event_y: HashMap<String, i32> = HashMap::new();
    let mut step_y = rows.lifeline_start_y + 1;
    let mut active_frames: Vec<ActiveFrame> = Vec::new();

    for (step_index, step) in diagram.steps.iter().enumerate() {
        if let SequenceStep::Activation(act) = step {
            let event_y = last_event_y
                .get(&act.participant)
                .copied()
                .unwrap_or(step_y)
                .min(lifeline_end);
            if act.active {
                let a = active_by.entry(act.participant.clone()).or_default();
                let depth = a.len() as i32;
                a.push((event_y, depth));
            } else if let Some(a) = active_by.get_mut(&act.participant)
                && let Some((sy, depth)) = a.pop()
            {
                activations.push(SequenceActivationPlacement {
                    participant: act.participant.clone(),
                    center_x: centers[idx[&act.participant] as usize],
                    start_y: sy,
                    end_y: event_y,
                    depth,
                });
            }
            continue;
        }
        let step_height = get_step_height(step, &centers, idx, compact);
        match step {
            SequenceStep::Note(note) => {
                let ix = get_indexes(idx, &note.over);
                if !ix.is_empty() {
                    let cx = (centers[*ix.iter().min().expect("ix is non-empty") as usize]
                        + centers[*ix.iter().max().expect("ix is non-empty") as usize])
                        / 2;
                    let lines = note_label_lines(&note.label);
                    let w = label_lines_width(&lines);
                    let tx = match note.position {
                        Some(NotePosition::Left) => cx - w - 2,
                        Some(NotePosition::Right) => cx + 2,
                        _ => cx - w / 2,
                    };
                    steps.push(SequenceStepPlacement::Note {
                        note: note.clone(),
                        text_lines: lines,
                        text_x: tx,
                        text_y: step_y + 1,
                    });
                }
            }
            SequenceStep::Fragment(frag) => {
                let mut bounds = frame_by_step
                    .get(&step_index)
                    .copied()
                    .or_else(|| fragment_frame_bounds(&centers, frag, active_frames.len() as i32));
                let mut walls_before: Option<SequenceWallPlacement> = None;
                if frag.kind == FragmentKind::Alt || frag.kind == FragmentKind::Loop {
                    if let Some(b) = bounds {
                        active_frames.push(ActiveFrame {
                            bounds: b,
                            boundary_y: step_y,
                        });
                    }
                } else if let Some(frame) = active_frames.last() {
                    bounds = Some(frame.bounds);
                    walls_before = Some(SequenceWallPlacement {
                        bounds: frame.bounds,
                        start_y: frame.boundary_y + 1,
                        end_y: step_y - 1,
                    });
                    if frag.kind == FragmentKind::End {
                        active_frames.pop();
                    } else if let Some(f) = active_frames.last_mut() {
                        f.boundary_y = step_y;
                    }
                }
                if let Some(b) = bounds {
                    steps.push(SequenceStepPlacement::Fragment {
                        fragment: frag.clone(),
                        label_text: fragment_label_text(frag),
                        bounds: b,
                        y: step_y,
                        walls_before,
                    });
                }
            }
            SequenceStep::Message(m) => {
                let fi = idx.get(&m.from).copied().unwrap_or(-1);
                let ti = idx.get(&m.to).copied().unwrap_or(-1);
                if fi < 0 || ti < 0 {
                    step_y += step_height;
                    continue;
                }
                let lines = message_label_lines(&message_label_text(m));
                if fi == ti {
                    let cx = centers[fi as usize];
                    let bottom_y = step_y + lines.len() as i32 + 1;
                    steps.push(SequenceStepPlacement::SelfMessage {
                        message: m.clone(),
                        label_lines: lines.clone(),
                        center_x: cx,
                        right_x: cx + self_loop_width_for(&lines),
                        top_y: step_y,
                        bottom_y,
                    });
                    if let Some(ap) = &m.activate {
                        let a = active_by.entry(ap.clone()).or_default();
                        let d = a.len() as i32;
                        a.push((bottom_y, d));
                    }
                    if let Some(dp) = &m.deactivate
                        && let Some(a) = active_by.get_mut(dp)
                        && let Some((sy, depth)) = a.pop()
                    {
                        activations.push(SequenceActivationPlacement {
                            participant: dp.clone(),
                            center_x: centers[idx[dp] as usize],
                            start_y: sy,
                            end_y: bottom_y,
                            depth,
                        });
                    }
                    last_event_y.insert(m.from.clone(), bottom_y);
                } else {
                    let (fx, tx) = (centers[fi as usize], centers[ti as usize]);
                    let dir: i32 = if tx > fx { 1 } else { -1 };
                    let (lx, rx) = (fx.min(tx), fx.max(tx));
                    let inline = inline_message_label(m, &lines, fx, tx, compact);
                    let arrow_y = if inline.is_some() {
                        step_y
                    } else {
                        step_y + lines.len() as i32
                    };
                    let rendered_w = inline
                        .as_ref()
                        .map(|s| vl(s))
                        .unwrap_or_else(|| label_lines_width(&lines));
                    let label_x = if inline.is_some() {
                        (lx + rx - rendered_w) / 2
                    } else {
                        lx + 2
                    };
                    steps.push(SequenceStepPlacement::Message {
                        message: m.clone(),
                        label_lines: lines,
                        label_x,
                        label_y: step_y,
                        arrow_y,
                        from_x: fx,
                        to_x: tx,
                        left_x: lx,
                        right_x: rx,
                        head_x: arrow_head_x(tx, dir, m.head),
                        direction: dir,
                        inline_label: inline,
                    });
                    if let Some(ap) = &m.activate {
                        let a = active_by.entry(ap.clone()).or_default();
                        let d = a.len() as i32;
                        a.push((arrow_y, d));
                    }
                    if let Some(dp) = &m.deactivate
                        && let Some(a) = active_by.get_mut(dp)
                        && let Some((sy, depth)) = a.pop()
                    {
                        activations.push(SequenceActivationPlacement {
                            participant: dp.clone(),
                            center_x: centers[idx[dp] as usize],
                            start_y: sy,
                            end_y: arrow_y,
                            depth,
                        });
                    }
                    last_event_y.insert(m.from.clone(), arrow_y);
                    last_event_y.insert(m.to.clone(), arrow_y);
                }
            }
            SequenceStep::Activation(_) => unreachable!(),
        }
        step_y += step_height;
    }
    for (participant, active) in active_by.iter_mut() {
        while let Some((sy, depth)) = active.pop() {
            activations.push(SequenceActivationPlacement {
                participant: participant.clone(),
                center_x: centers[idx[participant] as usize],
                start_y: sy,
                end_y: lifeline_end,
                depth,
            });
        }
    }
    SequencePlacementPlan {
        width,
        height,
        rows,
        participants,
        groups,
        activations,
        steps,
    }
}
