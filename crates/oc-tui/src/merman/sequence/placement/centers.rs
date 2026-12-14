//! Participant center resolution and group separation.

use super::bounds::{get_indexes, resolve_group_bounds};
use super::labels::{
    label_lines_width, mermaid_label_lines, message_width, note_label_lines,
    participant_header_width, self_loop_width,
};
use super::{GROUP_HORIZONTAL_PADDING, GroupRange};
use crate::merman::sequence::types::*;
use std::collections::HashMap;

pub(super) fn resolve_centers(
    diagram: &SequenceDiagram,
    idx: &HashMap<String, i32>,
    min_gap: i32,
    compact: bool,
) -> Vec<i32> {
    let n = diagram.participants.len();
    let mut gaps: Vec<i32> = (0..n.saturating_sub(1))
        .map(|i| {
            let l = participant_header_width(&diagram.participants[i].label, compact);
            let r = participant_header_width(&diagram.participants[i + 1].label, compact);
            min_gap.max((l + 1) / 2 + (r + 1) / 2 + 6)
            // Note: JS Math.ceil(w/2) == (w+1)/2 for integer w.
        })
        .collect();
    for m in &diagram.messages {
        let fi = idx.get(&m.from).copied().unwrap_or(-1);
        let ti = idx.get(&m.to).copied().unwrap_or(-1);
        if fi == ti && fi >= 0 && (fi as usize) < n.saturating_sub(1) {
            let next_w = label_lines_width(&mermaid_label_lines(
                &diagram.participants[(fi + 1) as usize].label,
            ));
            gaps[fi as usize] = gaps[fi as usize].max(self_loop_width(m) + (next_w + 1) / 2 + 2);
            continue;
        }
        if fi < 0 || ti < 0 || (fi - ti).abs() != 1 {
            continue;
        }
        let gi = fi.min(ti) as usize;
        gaps[gi] = gaps[gi].max(message_width(m) + 6);
    }
    for step in &diagram.steps {
        let SequenceStep::Note(note) = step else {
            continue;
        };
        let ix = get_indexes(idx, &note.over);
        if ix.len() == 1 && note.position.is_some() && note.position != Some(NotePosition::Over) {
            let pi = ix[0];
            let gi = if note.position == Some(NotePosition::Left) {
                pi - 1
            } else {
                pi
            };
            if gi >= 0 && (gi as usize) < gaps.len() {
                gaps[gi as usize] =
                    gaps[gi as usize].max(label_lines_width(&note_label_lines(&note.label)) + 4);
            }
            continue;
        }
        if ix.len() != 2 || (ix[0] - ix[1]).abs() != 1 {
            continue;
        }
        let gi = ix[0].min(ix[1]) as usize;
        gaps[gi] = gaps[gi].max(label_lines_width(&note_label_lines(&note.label)) + 4);
    }
    let first_w = diagram
        .participants
        .first()
        .map(|p| participant_header_width(&p.label, compact))
        .unwrap_or(0);
    let mut centers = vec![(first_w / 2).max(1)];
    for i in 1..n {
        centers.push(centers[i - 1] + gaps[i - 1]);
    }
    centers
}

pub(super) fn separate_groups(
    diagram: &SequenceDiagram,
    centers: &[i32],
    idx: &HashMap<String, i32>,
    ranges: &[GroupRange],
    compact: bool,
) -> Vec<i32> {
    let mut adjusted = centers.to_vec();
    for boundary in 0..adjusted.len().saturating_sub(1) {
        let groups = resolve_group_bounds(diagram, &adjusted, idx, ranges, compact);
        let lw = participant_header_width(&diagram.participants[boundary].label, compact);
        let rw = participant_header_width(&diagram.participants[boundary + 1].label, compact);
        let mut left_right = adjusted[boundary] - lw / 2 + lw - 1;
        let mut right_left = adjusted[boundary + 1] - rw / 2;
        let mut borders = false;
        for (i, range) in ranges.iter().enumerate() {
            if range.end == boundary as i32 {
                left_right = left_right.max(groups[i].right_x);
                borders = true;
            }
            if range.start == boundary as i32 + 1 {
                right_left = right_left.min(groups[i].left_x);
                borders = true;
            }
        }
        if !borders {
            continue;
        }
        let shift = left_right + GROUP_HORIZONTAL_PADDING + 1 - right_left;
        if shift <= 0 {
            continue;
        }
        for p in adjusted.iter_mut().skip(boundary + 1) {
            *p += shift;
        }
    }
    adjusted
}
