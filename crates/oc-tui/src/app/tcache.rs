//! Incremental transcript rendering (an opencode-rs performance addition; output is identical to
//! [`App::render_transcript_lines`], which stays as the reference implementation).
//!
//! The transcript is a list of rows (`transcript::build_rows`). Each row's rendered lines are
//! cached together with two hashes:
//!
//! - a cheap **fingerprint**: the row structure, the content revisions ([`Rev`]) of every message
//!   the row reads, a signature of the per-row UI state it reads (expanded toggles, the pending
//!   permission, pending inputs, background shells and their output, running subagent sessions)
//!   and, for footers with a scheduled retry, the countdown second;
//! - a **content key**: like the fingerprint, but with the content of each part instead of the
//!   whole message's revision, so the sibling rows of a streaming message (its tools, its reasoning)
//!   are reused while only the part that changed is rendered again.
//!
//! On every frame [`TranscriptCache::sync`] stamps fresh revisions on changed messages, finds the
//! first message that changed and rebuilds the row list only from the start of that turn (a user
//! message right after an `idle` marker), reusing every row whose fingerprint or content key is
//! unchanged. Settings that affect every row (width, theme, config, models, agent colours) drop the
//! rendered rows; the revert boundary, permission blocking and pending inputs rebuild the row list
//! (rendered rows are still reused by fingerprint).
//!
//! Rows are rendered lazily, bottom-up: a frame renders only the rows within the visible window's
//! distance from the bottom, then keeps rendering the rows above it within a small time budget, so
//! a resize or theme switch of a long session shows the visible part at once and completes the
//! rest over the next frames. Until every row is rendered the line count and the message marks are
//! unknown; the window is then addressed from the bottom, and message navigation finds its target
//! from the bottom ([`TranscriptCache::marks_from_bottom`]), completing the render
//! ([`App::transcript_complete`]) only for a target above every rendered row. Drawing reads the
//! visible window by reference.

#[cfg(test)]
use super::App;
use crate::api::types::*;
use crate::ui::text::*;
use crate::ui::transcript::{self, Entry, Node, Row};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};

mod env;
mod rows;
mod sync;

static BLANK: SLine = SLine {
    segs: Vec::new(),
    bg: None,
    click: None,
    image: None,
};

/// Counters for tests and benchmarks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub syncs: u64,
    /// Rows rendered (cache misses).
    pub rendered: u64,
    /// Full row-list rebuilds.
    pub full: u64,
    /// Row-list rebuilds from a turn start.
    pub partial: u64,
}

/// Inputs of `build_rows` beyond the message list. Any change rebuilds the whole row list (the
/// rendered rows themselves are still reused when their fingerprint matches).
#[derive(Clone, Debug, PartialEq)]
struct BuildKey {
    inputs: Vec<String>,
    compactions: Vec<String>,
    blocked: Vec<String>,
    turn_tokens: bool,
    verbosity: String,
    legacy: bool,
    boundary: Option<String>,
}

/// Per-row UI state, compared each frame.
#[derive(Clone, Debug, Default, PartialEq)]
struct DepSnap {
    expanded: HashMap<String, bool>,
    permission_tool: Option<String>,
    pending_inputs: HashMap<String, String>,
    shells: HashSet<String>,
    shell_output: HashMap<String, String>,
    running: HashSet<String>,
    reply_epoch: u64,
}

/// The same state, borrowed from the app for this frame.
struct DepView<'a> {
    expanded: &'a HashMap<String, bool>,
    permission_tool: Option<String>,
    pending_inputs: HashMap<String, String>,
    shells: HashSet<String>,
    shell_output: &'a HashMap<String, String>,
    running: HashSet<String>,
    reply_epoch: u64,
}

impl DepView<'_> {
    fn matches(&self, s: &DepSnap) -> bool {
        *self.expanded == s.expanded
            && self.permission_tool == s.permission_tool
            && self.pending_inputs == s.pending_inputs
            && self.shells == s.shells
            && self.running == s.running
            && self.reply_epoch == s.reply_epoch
            && *self.shell_output == s.shell_output
    }
    fn snapshot(&self) -> DepSnap {
        DepSnap {
            expanded: self.expanded.clone(),
            permission_tool: self.permission_tool.clone(),
            pending_inputs: self.pending_inputs.clone(),
            shells: self.shells.clone(),
            shell_output: self.shell_output.clone(),
            running: self.running.clone(),
            reply_epoch: self.reply_epoch,
        }
    }
}

/// What a row reads besides the row structure.
#[derive(Clone, Debug, Default)]
struct RowInfo {
    /// Visible indices of the messages whose content the row reads.
    msgs: Vec<usize>,
    /// Ids the per-row UI state is keyed by (message, tool, shell and subagent session ids).
    tokens: Vec<String>,
    /// Group ids (expanded toggles).
    groups: Vec<String>,
    /// `retry.at` of footers with a scheduled retry (time-dependent).
    retries: Vec<i64>,
}

struct CRow {
    row: Row,
    info: RowInfo,
    /// Session IDs the rendered lines mention, with the label each showed (`None`: plain).
    links: Vec<(String, Option<String>)>,
    fp: u64,
    key: u64,
    deps: u64,
    time: u64,
    /// Rendered lines; `None` until the row is rendered (lazily, bottom-up).
    lines: Option<Vec<SLine>>,
    /// Mark candidate: (message id, user).
    cand: Option<(String, bool)>,
    /// Index of the row's leading blank line in the flattened transcript (valid when complete).
    start: usize,
}

impl CRow {
    /// Lines the row occupies (a blank separator plus its lines; 0 when it renders nothing).
    fn span(&self) -> usize {
        match &self.lines {
            Some(l) if !l.is_empty() => l.len() + 1,
            _ => 0,
        }
    }
    /// The row's lines bottom-up, with its leading blank last.
    fn rev_lines(&self) -> impl Iterator<Item = &SLine> {
        let lines: &[SLine] = self.lines.as_deref().unwrap_or(&[]);
        let lead: &[SLine] = if lines.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&BLANK)
        };
        lines.iter().rev().chain(lead.iter())
    }
}

/// Time a budgeted sync may spend rendering rows beyond the visible window.
const RENDER_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

#[derive(Default)]
pub struct TranscriptCache {
    style: Option<u64>,
    built: bool,
    build: Option<BuildKey>,
    deps: Option<DepSnap>,
    revs: Vec<u64>,
    index: HashMap<String, usize>,
    rows: Vec<CRow>,
    /// Turn starts the row list can be rebuilt from: (visible message index, row index).
    restarts: Vec<(usize, usize)>,
    /// Rows with a retry countdown.
    timed: Vec<usize>,
    marks: Vec<(usize, String, bool)>,
    mark_ids: HashSet<String>,
    body: usize,
    extra: Vec<SLine>,
    hint_msg: Option<usize>,
    revert_count: usize,
    /// Rows not rendered yet (ascending).
    pending: Vec<usize>,
    /// First row whose line start (and marks) must be recomputed once every row is rendered.
    layout_from: Option<usize>,
    /// Every row is rendered and the line starts and marks are valid.
    complete: bool,
    sid: String,
    width: usize,
    /// Labels of every session ID a rendered row mentions, as of the last sync (`used` in
    /// `ui/session-link.ts`): a change re-renders only the rows that mention that ID (#63247).
    links: HashMap<String, Option<String>>,
    /// Background render budget per budgeted sync (default [`RENDER_BUDGET`]; tests set it).
    pub budget: Option<std::time::Duration>,
    pub stats: Stats,
}

/// `io::Write` adapter that feeds serialized bytes into a hasher.
struct HashWriter<'a>(&'a mut DefaultHasher);

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_ser<T: serde::Serialize>(v: &T, h: &mut DefaultHasher) {
    let _ = serde_json::to_writer(HashWriter(h), v);
}

fn walk<'r>(
    nodes: &'r [Node],
    level: usize,
    f: &mut impl FnMut(&'r Entry),
    g: &mut impl FnMut(transcript::GroupKind, &'r [Node], usize),
) {
    for n in nodes {
        match n {
            Node::Entry(e) => f(e),
            Node::Group { kind, children, .. } => {
                g(*kind, children, level);
                walk(children, level + 1, f, g);
            }
        }
    }
}

fn walk_row<'r>(
    row: &'r Row,
    f: &mut impl FnMut(&'r Entry),
    g: &mut impl FnMut(transcript::GroupKind, &'r [Node], usize),
) {
    match row {
        Row::Entry(e) => f(e),
        Row::Group { kind, children, .. } => {
            g(*kind, children, 0);
            walk(children, 1, f, g);
        }
    }
}

/// Visible messages: queued prompts and messages past the revert boundary are hidden. Borrowed
/// when that leaves a prefix of the list (the common case).
fn visible<'a>(
    all: &'a [Message],
    queued: &HashSet<&str>,
    boundary: Option<&str>,
) -> Cow<'a, [Message]> {
    if queued.is_empty() && boundary.is_none() {
        return Cow::Borrowed(all);
    }
    // The revert boundary is a position: messages at/after it are hidden.
    let boundary_pos = boundary.and_then(|b| all.iter().position(|m| m.id == b));
    let keep = |m: &Message, at: usize| {
        !queued.contains(m.id.as_str()) && boundary_pos.is_none_or(|pos| at < pos)
    };
    let n = all
        .iter()
        .enumerate()
        .position(|(at, m)| !keep(m, at))
        .unwrap_or(all.len());
    if all[n..]
        .iter()
        .enumerate()
        .all(|(offset, m)| !keep(m, n + offset))
    {
        return Cow::Borrowed(&all[..n]);
    }
    Cow::Owned(
        all.iter()
            .enumerate()
            .filter(|(at, m)| keep(m, *at))
            .map(|(_, m)| m.clone())
            .collect(),
    )
}

fn has_text(m: &Message) -> bool {
    m.content
        .iter()
        .any(|c| matches!(c, Content::Text { text, .. } if !text.trim().is_empty()))
}

/// Everything rendering borrows from the app, built only when a row has to be rendered.
pub(super) struct Env<'a> {
    pub models: &'a [ModelInfo],
    pub colors: HashMap<String, crate::theme::Rgba>,
    pub expanded: &'a HashMap<String, bool>,
    pub permission_tool: Option<String>,
    pub pending_inputs: HashMap<String, String>,
    pub shells: HashSet<String>,
    pub running: HashSet<String>,
    pub session_agent: Option<String>,
    pub home: String,
    /// Videos finished replies name that the existence checks have found.
    pub reply_media: Vec<crate::app::media::MediaItem>,
}

static NO_EXPANDED: std::sync::LazyLock<HashMap<String, bool>> =
    std::sync::LazyLock::new(HashMap::new);

impl TranscriptCache {
    /// Number of transcript lines (valid when [`TranscriptCache::is_complete`]).
    pub fn len(&self) -> usize {
        self.body + self.extra.len()
    }

    /// Every row is rendered: [`TranscriptCache::len`], the marks and top-based access are valid.
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// The `h` lines ending `from_bottom` lines above the bottom, followed by `slack` blank lines
    /// (fewer when the transcript is shorter). Only needs the rows within that distance.
    pub fn window_bottom(&self, from_bottom: usize, h: usize, slack: usize) -> Vec<&SLine> {
        let mut out: Vec<&SLine> = std::iter::repeat_n(&BLANK, slack)
            .chain(self.extra.iter().rev())
            .chain(self.rows.iter().rev().flat_map(|r| r.rev_lines()))
            .skip(from_bottom)
            .take(h)
            .collect();
        out.reverse();
        out
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn marks(&self) -> &[(usize, String, bool)] {
        &self.marks
    }

    /// Marks of the rendered rows at the bottom, counted from the bottom: (lines from the mark's
    /// line to the end of the transcript, message id, user), nearest the bottom first. Valid
    /// before the rows above are rendered; the topmost message read is left out then, as its rows
    /// may continue above.
    pub fn marks_from_bottom(&self) -> Vec<(usize, String, bool)> {
        let mut out: Vec<(usize, String, bool)> = Vec::new();
        let mut at: HashMap<&str, usize> = HashMap::new();
        let mut below = self.extra.len();
        let mut top: Option<&str> = None;
        let mut all = true;
        for c in self.rows.iter().rev() {
            if c.lines.is_none() {
                all = false;
                break;
            }
            let span = c.span();
            if span > 0
                && let Some((id, user)) = &c.cand
            {
                // A message's mark is its topmost row's.
                let mark = (below + span - usize::from(*user), id.clone(), *user);
                match at.get(id.as_str()) {
                    Some(&i) => out[i] = mark,
                    None => {
                        at.insert(id, out.len());
                        out.push(mark);
                    }
                }
                top = Some(id);
            }
            below += span;
        }
        if !all && let Some(top) = top {
            out.retain(|(_, id, _)| id != top);
        }
        out.sort_by_key(|(d, _, _)| *d);
        out
    }

    /// Lines from `offset` on, by reference.
    pub fn iter_from(&self, offset: usize) -> impl Iterator<Item = &SLine> + '_ {
        let ri = self.rows.partition_point(|r| r.start + r.span() <= offset);
        let first = self.rows.get(ri).map(|r| r.start).unwrap_or(self.body);
        let body = self.rows[ri..].iter().flat_map(|r| {
            let lines: &[SLine] = r.lines.as_deref().unwrap_or(&[]);
            let lead: &[SLine] = if lines.is_empty() {
                &[]
            } else {
                std::slice::from_ref(&BLANK)
            };
            lead.iter().chain(lines.iter())
        });
        body.chain(self.extra.iter())
            .skip(offset.saturating_sub(first))
    }

    /// Owned copy of lines `a..b`.
    pub fn range(&self, a: usize, b: usize) -> Vec<SLine> {
        if b <= a {
            return vec![];
        }
        self.iter_from(a).take(b - a).cloned().collect()
    }

    /// The whole transcript (tests).
    pub fn to_vec(&self) -> Vec<SLine> {
        self.range(0, self.len())
    }
}

#[cfg(test)]
#[path = "tcache_tests.rs"]
mod tests;
