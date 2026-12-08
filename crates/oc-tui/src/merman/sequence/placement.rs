//! Port of upstream `sequence/placement.ts`.
use super::options::normalize_sequence_min_participant_gap;
use super::types::*;
use crate::merman::core::text::diagram_text_width;
use std::collections::HashMap;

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

fn vl(v: &str) -> i32 {
    diagram_text_width(v)
}

pub fn mermaid_label_lines(label: &str) -> Vec<String> {
    // JS split(/(?:<br\s*\/?\s*>|\\n)/i) then trimEnd each line.
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = label.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // Check <br...> (case-insensitive, JS \s)
        if chars[i] == '<'
            && i + 2 < chars.len()
            && (chars[i + 1] == 'b' || chars[i + 1] == 'B')
            && (chars[i + 2] == 'r' || chars[i + 2] == 'R')
        {
            let mut j = i + 3;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '/' {
                j += 1;
            }
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '>' {
                out.push(cur.trim_end().to_string());
                cur = String::new();
                i = j + 1;
                continue;
            }
        }
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == 'n' {
            out.push(cur.trim_end().to_string());
            cur = String::new();
            i += 2;
            continue;
        }
        cur.push(chars[i]);
        i += 1;
    }
    out.push(cur.trim_end().to_string());
    if out.is_empty() {
        vec![String::new()]
    } else {
        out
    }
}

fn note_label_lines(label: &str) -> Vec<String> {
    let lines = mermaid_label_lines(label);
    let w = label_lines_width(&lines);
    let pad = " ".repeat(NOTE_HORIZONTAL_PADDING as usize);
    lines
        .iter()
        .map(|l| format!("{pad}{l}{}{pad}", " ".repeat((w - vl(l)).max(0) as usize)))
        .collect()
}
fn message_label_text(m: &SequenceMessage) -> String {
    match m.number {
        Some(n) => format!("{n}. {}", m.label),
        None => m.label.clone(),
    }
}
fn participant_header_width(label: &str, compact: bool) -> i32 {
    let w = label_lines_width(&mermaid_label_lines(label));
    if compact { w } else { w.max(3) }
}
fn fragment_label_text(f: &SequenceFragment) -> String {
    if f.kind == FragmentKind::End {
        return String::new();
    }
    let prefix = if f.kind == FragmentKind::Loop {
        "↻ loop"
    } else if f.kind == FragmentKind::Alt {
        "alt"
    } else {
        "else"
    };
    format!(" {prefix}: {} ", f.label)
}
fn message_label_lines(label: &str) -> Vec<String> {
    mermaid_label_lines(label)
}
fn label_lines_width(lines: &[String]) -> i32 {
    lines.iter().map(|l| vl(l)).max().unwrap_or(0)
}
fn message_width(m: &SequenceMessage) -> i32 {
    label_lines_width(&message_label_lines(&message_label_text(m)))
}
fn self_loop_width_for(lines: &[String]) -> i32 {
    (label_lines_width(lines) + 4).max(10)
}
fn self_loop_width(m: &SequenceMessage) -> i32 {
    self_loop_width_for(&message_label_lines(&message_label_text(m)))
}
fn arrow_head_x(to_x: i32, dir: i32, head: Option<SequenceArrowHead>) -> i32 {
    if head.is_none() { to_x } else { to_x - dir }
}
fn inline_message_label(
    m: &SequenceMessage,
    lines: &[String],
    from_x: i32,
    to_x: i32,
    compact: bool,
) -> Option<String> {
    if !compact || m.from == m.to || lines.len() != 1 {
        return None;
    }
    let label = format!(" {} ", lines[0]);
    if vl(&label) <= (to_x - from_x).abs() - 3 {
        Some(label)
    } else {
        None
    }
}

fn get_step_height(
    step: &SequenceStep,
    centers: &[i32],
    idx: &HashMap<String, i32>,
    compact: bool,
) -> i32 {
    match step {
        SequenceStep::Note(n) => note_label_lines(&n.label).len() as i32 + 2,
        SequenceStep::Activation(_) => 0,
        SequenceStep::Fragment(_) => 2,
        SequenceStep::Message(m) => {
            let lines = message_label_lines(&message_label_text(m));
            let fi = idx.get(&m.from).copied().unwrap_or(-1);
            let ti = idx.get(&m.to).copied().unwrap_or(-1);
            let from_x = if fi >= 0 {
                centers.get(fi as usize).copied()
            } else {
                None
            };
            let to_x = if ti >= 0 {
                centers.get(ti as usize).copied()
            } else {
                None
            };
            if let (Some(fx), Some(tx)) = (from_x, to_x) {
                if inline_message_label(m, &lines, fx, tx, compact).is_some() {
                    return 2;
                }
            }
            lines.len() as i32 + if m.from == m.to { 3 } else { 2 }
        }
    }
}

fn participant_indexes(parts: &[SequenceParticipant]) -> HashMap<String, i32> {
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.clone(), i as i32))
        .collect()
}
fn get_indexes(idx: &HashMap<String, i32>, ids: &[String]) -> Vec<i32> {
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

struct GroupRange {
    group: SequenceParticipantGroup,
    start: i32,
    end: i32,
}
fn get_group_ranges(diagram: &SequenceDiagram, idx: &HashMap<String, i32>) -> Vec<GroupRange> {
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
                    start: *ix.iter().min().unwrap(),
                    end: *ix.iter().max().unwrap(),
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
            let cx = (centers[*ix.iter().min().unwrap() as usize]
                + centers[*ix.iter().max().unwrap() as usize])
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
fn resolve_group_bounds(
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
            rx += extra.div_ceil(2);
            SequenceGroupPlacement {
                label_text,
                left_x: lx,
                right_x: rx,
            }
        })
        .collect()
}
fn expand_bounds(b: &mut SequenceHorizontalBounds, lx: i32, rx: i32) {
    b.left_x = b.left_x.min(lx);
    b.right_x = b.right_x.max(rx);
}
fn get_diagram_content_bounds(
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
fn fragment_frame_bounds(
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
fn fragment_bounds_by_step(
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
        let (start_idx, fb) = active.pop().unwrap();
        by_step.insert(start_idx, fb.clone());
        if let Some(parent) = active.last_mut() {
            expand_bounds(&mut parent.1, fb.left_x - 1, fb.right_x + 1);
        }
    }
    for (si, fb) in active {
        by_step.insert(si, fb);
    }
    by_step
}

fn resolve_centers(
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

fn separate_groups(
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
            } else if let Some(a) = active_by.get_mut(&act.participant) {
                if let Some((sy, depth)) = a.pop() {
                    activations.push(SequenceActivationPlacement {
                        participant: act.participant.clone(),
                        center_x: centers[idx[&act.participant] as usize],
                        start_y: sy,
                        end_y: event_y,
                        depth,
                    });
                }
            }
            continue;
        }
        let step_height = get_step_height(step, &centers, idx, compact);
        match step {
            SequenceStep::Note(note) => {
                let ix = get_indexes(idx, &note.over);
                if !ix.is_empty() {
                    let cx = (centers[*ix.iter().min().unwrap() as usize]
                        + centers[*ix.iter().max().unwrap() as usize])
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
                    if let Some(dp) = &m.deactivate {
                        if let Some(a) = active_by.get_mut(dp) {
                            if let Some((sy, depth)) = a.pop() {
                                activations.push(SequenceActivationPlacement {
                                    participant: dp.clone(),
                                    center_x: centers[idx[dp] as usize],
                                    start_y: sy,
                                    end_y: bottom_y,
                                    depth,
                                });
                            }
                        }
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
                    if let Some(dp) = &m.deactivate {
                        if let Some(a) = active_by.get_mut(dp) {
                            if let Some((sy, depth)) = a.pop() {
                                activations.push(SequenceActivationPlacement {
                                    participant: dp.clone(),
                                    center_x: centers[idx[dp] as usize],
                                    start_y: sy,
                                    end_y: arrow_y,
                                    depth,
                                });
                            }
                        }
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
