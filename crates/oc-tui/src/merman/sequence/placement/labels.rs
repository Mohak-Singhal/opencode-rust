//! Label text, wrapping and width measurements for sequence messages, notes and fragments.

use super::NOTE_HORIZONTAL_PADDING;
use crate::merman::core::text::diagram_text_width;
use crate::merman::sequence::types::*;
use std::collections::HashMap;

pub(super) fn vl(v: &str) -> i32 {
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

pub(super) fn note_label_lines(label: &str) -> Vec<String> {
    let lines = mermaid_label_lines(label);
    let w = label_lines_width(&lines);
    let pad = " ".repeat(NOTE_HORIZONTAL_PADDING as usize);
    lines
        .iter()
        .map(|l| format!("{pad}{l}{}{pad}", " ".repeat((w - vl(l)).max(0) as usize)))
        .collect()
}
pub(super) fn message_label_text(m: &SequenceMessage) -> String {
    match m.number {
        Some(n) => format!("{n}. {}", m.label),
        None => m.label.clone(),
    }
}
pub(super) fn participant_header_width(label: &str, compact: bool) -> i32 {
    let w = label_lines_width(&mermaid_label_lines(label));
    if compact { w } else { w.max(3) }
}
pub(super) fn fragment_label_text(f: &SequenceFragment) -> String {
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
pub(super) fn message_label_lines(label: &str) -> Vec<String> {
    mermaid_label_lines(label)
}
pub(super) fn label_lines_width(lines: &[String]) -> i32 {
    lines.iter().map(|l| vl(l)).max().unwrap_or(0)
}
pub(super) fn message_width(m: &SequenceMessage) -> i32 {
    label_lines_width(&message_label_lines(&message_label_text(m)))
}
pub(super) fn self_loop_width_for(lines: &[String]) -> i32 {
    (label_lines_width(lines) + 4).max(10)
}
pub(super) fn self_loop_width(m: &SequenceMessage) -> i32 {
    self_loop_width_for(&message_label_lines(&message_label_text(m)))
}
pub(super) fn arrow_head_x(to_x: i32, dir: i32, head: Option<SequenceArrowHead>) -> i32 {
    if head.is_none() { to_x } else { to_x - dir }
}
pub(super) fn inline_message_label(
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

pub(super) fn get_step_height(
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
            if let (Some(fx), Some(tx)) = (from_x, to_x)
                && inline_message_label(m, &lines, fx, tx, compact).is_some()
            {
                return 2;
            }
            lines.len() as i32 + if m.from == m.to { 3 } else { 2 }
        }
    }
}
