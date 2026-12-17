//! Thought-group helpers for the reasoning renderer.

use super::*;

/// Non-empty, non-pending reasoning parts of the group.
pub(super) fn group_thoughts<'g>(g: &Group<'g, '_>) -> Vec<(&'g Message, &'g Content)> {
    let ctx: &'g RCtx = g.ctx;
    g.entries
        .iter()
        .filter(|e| !g.is_pending(e))
        .filter_map(|e| match e {
            Entry::Part(r) => {
                let m = ctx.message(&r.message)?;
                let p = resolve_part(m, &r.part)?;
                match p {
                    Content::Reasoning { text, .. } if !reasoning_content(text).is_empty() => {
                        Some((m, p))
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect()
}

/// Title of the latest thought, cleared when a later untitled thought has completed.
pub(super) fn latest_thought_title(thoughts: &[(&Message, &Content)]) -> Option<String> {
    let mut latest: Option<String> = None;
    for (m, p) in thoughts {
        if let Content::Reasoning { text, time, .. } = p {
            match reasoning_title(&reasoning_content(text)) {
                Some(t) => latest = Some(t),
                None => {
                    if time.as_ref().and_then(|t| t.completed).is_some()
                        || m.time.completed.is_some()
                    {
                        latest = None;
                    }
                }
            }
        }
    }
    latest
}

pub(super) fn thoughts_duration(thoughts: &[(&Message, &Content)]) -> i64 {
    thoughts
        .iter()
        .map(|(_, p)| match p {
            Content::Reasoning { time: Some(t), .. } => {
                t.completed.map(|c| (c - t.created).max(0)).unwrap_or(0)
            }
            _ => 0,
        })
        .sum()
}
