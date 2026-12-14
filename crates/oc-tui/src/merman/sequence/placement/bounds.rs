//! Participant indexes, group ranges and horizontal content bounds of steps, groups and fragments.

use super::labels::{
    fragment_label_text, label_lines_width, message_width, note_label_lines,
    participant_header_width, self_loop_width, vl,
};
use super::{
    FRAGMENT_HORIZONTAL_OVERHANG, GROUP_HORIZONTAL_PADDING, GroupRange, SequenceGroupPlacement,
    SequenceHorizontalBounds,
};
use crate::merman::sequence::types::*;
use std::collections::HashMap;

pub(super) fn participant_indexes(parts: &[SequenceParticipant]) -> HashMap<String, i32> {
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.clone(), i as i32))
        .collect()
}
pub(super) fn get_indexes(idx: &HashMap<String, i32>, ids: &[String]) -> Vec<i32> {
    ids.iter()
        .filter_map(|id| idx.get(id).copied())
        .filter(|i| *i >= 0)
        .collect()
}

fn group_label_text(g: &SequenceParticipantGroup) -> String {
    if g.label.is_empty() {
        String::new()
    } else {
        format!(" {} ", g.label)
    }
}

pub(super) fn get_group_ranges(
    diagram: &SequenceDiagram,
    idx: &HashMap<String, i32>,
) -> Vec<GroupRange> {
    diagram
        .groups
        .iter()
        .filter_map(|g| {
            let ix = get_indexes(idx, &g.participant_ids);
            if ix.is_empty() {
                None
            } else {
                Some(GroupRange {
                    group: g.clone(),
                    start: *ix.iter().min().expect("ix is non-empty"),
                    end: *ix.iter().max().expect("ix is non-empty"),
                })
            }
        })
        .collect()
}
fn step_participant_indexes(step: &SequenceStep, idx: &HashMap<String, i32>) -> Vec<i32> {
    match step {
        SequenceStep::Message(m) => get_indexes(idx, &[m.from.clone(), m.to.clone()]),
        SequenceStep::Note(n) => get_indexes(idx, &n.over),
        _ => Vec::new(),
    }
}
fn get_step_content_bounds(
    step: &SequenceStep,
    centers: &[i32],
    idx: &HashMap<String, i32>,
) -> Option<SequenceHorizontalBounds> {
    match step {
        SequenceStep::Message(m) => {
            let fi = idx.get(&m.from).copied().unwrap_or(-1);
            let ti = idx.get(&m.to).copied().unwrap_or(-1);
            if fi < 0 || ti < 0 {
                return None;
            }
            let (fx, tx) = (centers[fi as usize], centers[ti as usize]);
            if fi == ti {
                return Some(SequenceHorizontalBounds {
                    left_x: fx,
                    right_x: fx + self_loop_width(m),
                });
            }
            let (lx, rx) = (fx.min(tx), fx.max(tx));
            let llx = lx + 2;
            Some(SequenceHorizontalBounds {
                left_x: lx.min(llx),
                right_x: rx.max(llx + message_width(m) - 1),
            })
        }
        SequenceStep::Note(n) => {
            let ix = get_indexes(idx, &n.over);
            if ix.is_empty() {
                return None;
            }
            let cx = (centers[*ix.iter().min().expect("ix is non-empty") as usize]
                + centers[*ix.iter().max().expect("ix is non-empty") as usize])
                / 2;
            let lines = note_label_lines(&n.label);
            let w = label_lines_width(&lines);
            let lx = match n.position {
                Some(NotePosition::Left) => cx - w - 2,
                Some(NotePosition::Right) => cx + 2,
                _ => cx - w / 2,
            };
            Some(SequenceHorizontalBounds {
                left_x: lx,
                right_x: lx + w - 1,
            })
        }
        _ => None,
    }
}
fn range_contains(range: &GroupRange, ix: &[i32]) -> bool {
    !ix.is_empty() && ix.iter().all(|i| *i >= range.start && *i <= range.end)
}
pub(super) fn resolve_group_bounds(
    diagram: &SequenceDiagram,
    centers: &[i32],
    idx: &HashMap<String, i32>,
    ranges: &[GroupRange],
    compact: bool,
) -> Vec<SequenceGroupPlacement> {
    ranges
        .iter()
        .map(|range| {
            let mut cl = centers[range.start as usize];
            let mut cr = centers[range.end as usize];
            for i in range.start..=range.end {
                let hw = participant_header_width(&diagram.participants[i as usize].label, compact);
                let hs = centers[i as usize] - hw / 2;
                cl = cl.min(hs);
                cr = cr.max(hs + hw - 1);
            }
            for step in &diagram.steps {
                let ix = step_participant_indexes(step, idx);
                if !range_contains(range, &ix) {
                    continue;
                }
                if let Some(b) = get_step_content_bounds(step, centers, idx) {
                    cl = cl.min(b.left_x);
                    cr = cr.max(b.right_x);
                }
            }
            let label_text = group_label_text(&range.group);
            let mut lx = cl - GROUP_HORIZONTAL_PADDING;
            let mut rx = cr + GROUP_HORIZONTAL_PADDING;
            let extra = (vl(&label_text) + 4 - (rx - lx + 1)).max(0);
            lx -= extra / 2;
            rx += (extra + 1) / 2;
            SequenceGroupPlacement {
                label_text,
                left_x: lx,
                right_x: rx,
            }
        })
        .collect()
}
pub(super) fn expand_bounds(b: &mut SequenceHorizontalBounds, lx: i32, rx: i32) {
    b.left_x = b.left_x.min(lx);
    b.right_x = b.right_x.max(rx);
}
pub(super) fn get_diagram_content_bounds(
    diagram: &SequenceDiagram,
    centers: &[i32],
    idx: &HashMap<String, i32>,
    compact: bool,
) -> SequenceHorizontalBounds {
    let mut b = SequenceHorizontalBounds {
        left_x: 0,
        right_x: 0,
    };
    for (i, p) in diagram.participants.iter().enumerate() {
        let hw = participant_header_width(&p.label, compact);
        let ls = centers[i] - hw / 2;
        expand_bounds(&mut b, ls, ls + hw - 1);
    }
    for step in &diagram.steps {
        if let Some(c) = get_step_content_bounds(step, centers, idx) {
            expand_bounds(&mut b, c.left_x, c.right_x);
        }
    }
    b
}
pub(super) fn fragment_frame_bounds(
    centers: &[i32],
    fragment: &SequenceFragment,
    depth: i32,
) -> Option<SequenceHorizontalBounds> {
    let l = *centers.first()?;
    let r = *centers.last()?;
    let lx = l - FRAGMENT_HORIZONTAL_OVERHANG + depth;
    let prx = r + FRAGMENT_HORIZONTAL_OVERHANG - depth;
    Some(SequenceHorizontalBounds {
        left_x: lx,
        right_x: prx.max(lx + 2 + vl(&fragment_label_text(fragment)) + 1),
    })
}
pub(super) fn fragment_bounds_by_step(
    centers: &[i32],
    steps: &[SequenceStep],
    idx: &HashMap<String, i32>,
) -> HashMap<usize, SequenceHorizontalBounds> {
    let mut by_step: HashMap<usize, SequenceHorizontalBounds> = HashMap::new();
    let mut active: Vec<(usize, SequenceHorizontalBounds)> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        if !matches!(step, SequenceStep::Fragment(_)) {
            if let Some(c) = get_step_content_bounds(step, centers, idx) {
                for (_, f) in active.iter_mut() {
                    expand_bounds(f, c.left_x - 1, c.right_x + 1);
                }
            }
            continue;
        }
        let SequenceStep::Fragment(frag) = step else {
            unreachable!()
        };
        let Some(bounds) = fragment_frame_bounds(centers, frag, active.len() as i32) else {
            continue;
        };
        if frag.kind == FragmentKind::Alt || frag.kind == FragmentKind::Loop {
            active.push((index, bounds));
            continue;
        }
        let Some(frame) = active.last_mut() else {
            continue;
        };
        expand_bounds(&mut frame.1, bounds.left_x, bounds.right_x);
        if frag.kind != FragmentKind::End {
            continue;
        }
        let (start_idx, fb) = active
            .pop()
            .expect("every End fragment closes a fragment the parser opened");
        by_step.insert(start_idx, fb);
        if let Some(parent) = active.last_mut() {
            expand_bounds(&mut parent.1, fb.left_x - 1, fb.right_x + 1);
        }
    }
    for (si, fb) in active {
        by_step.insert(si, fb);
    }
    by_step
}
