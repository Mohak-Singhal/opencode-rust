//! Equivalence of the incremental transcript cache with the reference render.
use super::*;
use serde_json::json;

use super::super::perf::{delta, ev, long_session, perf_app, start_stream};

mod more;
mod more2;
/// The cache must produce exactly the reference render: every line, every mark.
fn check(app: &mut App, sid: &str, width: usize, what: &str) {
    app.transcript_sync(sid, width);
    let (lines, marks) = app.render_transcript_lines(sid, width);
    let got = app.tcache.to_vec();
    for (i, (a, b)) in got.iter().zip(lines.iter()).enumerate() {
        assert_eq!(a, b, "{what}: line {i} differs");
    }
    assert_eq!(got.len(), lines.len(), "{what}: line count");
    assert_eq!(app.tcache.marks(), &marks[..], "{what}: marks");
    let n = lines.len();
    for off in [0, n / 3, n / 2, n.saturating_sub(6)] {
        let end = (off + 9).min(n);
        assert_eq!(
            app.tcache.range(off, end),
            lines[off..end].to_vec(),
            "{what}: window at {off}"
        );
    }
}

fn e(app: &mut App, kind: &str, data: serde_json::Value) {
    app.on_event(ev(kind, data));
}

/// Toggle expandable rows (groups, tools, errors), checking after each.
fn toggle_all(app: &mut App, sid: &str, width: usize, what: &str) {
    let (lines, _) = app.render_transcript_lines(sid, width);
    let mut keys: Vec<String> = lines
        .iter()
        .filter_map(|l| match &l.click {
            Some(Click::ToggleGroup(id)) | Some(Click::ToggleTool(id)) => Some(id.clone()),
            Some(Click::ToggleError(id)) => Some(format!("error:{id}")),
            _ => None,
        })
        .collect();
    keys.dedup();
    for k in keys.iter().rev().take(6) {
        let v = app.view(sid);
        let cur = v.expanded.get(k).copied().unwrap_or(false);
        v.expanded.insert(k.clone(), !cur);
        check(app, sid, width, &format!("{what}: toggle {k}"));
    }
}
