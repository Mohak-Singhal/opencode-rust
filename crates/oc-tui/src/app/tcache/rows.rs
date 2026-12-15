//! The cached-row pool and the per-row render context: fingerprints, content keys, dependency hashes, and relinking.

use super::{CRow, DepView, Env, RowInfo, Stats, has_text, hash_ser, walk_row};
use crate::api::types::{Content, Message};
use crate::app::App;
use crate::ui::markdown::SessionLinks;
use crate::ui::text::SLine;
use crate::ui::transcript::{self, Entry, Node, Row};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

/// A user message the row list can be split at: rows before it never depend on what follows.
/// It must not be a pending input, and with turn-token rows on it must directly follow an `idle`
/// marker (the turn-usage accumulator is empty there).
pub(super) fn qualifies(
    vis: &[Message],
    i: usize,
    inputs: &HashSet<String>,
    turn_tokens: bool,
    legacy: bool,
) -> bool {
    let Some(m) = vis.get(i) else { return false };
    if m.kind != "user" || inputs.contains(&m.id) {
        return false;
    }
    !turn_tokens || i == 0 || (!legacy && vis[i - 1].kind == "idle")
}

/// Old rows available for reuse, by fingerprint and by content key.
pub(super) struct Pool {
    rows: Vec<Option<CRow>>,
    by_fp: HashMap<u64, usize>,
    by_key: HashMap<u64, usize>,
}

impl Pool {
    pub(super) fn new(rows: Vec<CRow>) -> Pool {
        let by_fp = rows.iter().enumerate().map(|(i, c)| (c.fp, i)).collect();
        let by_key = rows.iter().enumerate().map(|(i, c)| (c.key, i)).collect();
        Pool {
            rows: rows.into_iter().map(Some).collect(),
            by_fp,
            by_key,
        }
    }
    fn take(&mut self, i: usize) -> Option<CRow> {
        let c = self.rows.get_mut(i)?.take()?;
        self.by_fp.remove(&c.fp);
        self.by_key.remove(&c.key);
        Some(c)
    }
    fn by_fp(&mut self, fp: u64) -> Option<CRow> {
        let i = *self.by_fp.get(&fp)?;
        self.take(i)
    }
    fn by_key(&mut self, key: u64) -> Option<CRow> {
        let i = *self.by_key.get(&key)?;
        self.take(i)
    }
}

/// Per-sync context.
pub(super) struct Cx<'a, 'b> {
    pub(super) app: &'a App,
    pub(super) sid: &'b str,
    pub(super) width: usize,
    pub(super) vis: &'b [Message],
    pub(super) now: i64,
    pub(super) legacy: bool,
    pub(super) tps: bool,
    pub(super) view: &'b DepView<'a>,
    pub(super) env: &'b std::cell::OnceCell<Env<'a>>,
    pub(super) index: &'b HashMap<String, usize>,
    pub(super) light: bool,
    pub(super) stats: &'b mut Stats,
}

impl Cx<'_, '_> {
    pub(super) fn pos(&self, id: &str) -> Option<usize> {
        if let Some(&i) = self.index.get(id)
            && self.vis.get(i).is_some_and(|m| m.id == id)
        {
            return Some(i);
        }
        self.vis.iter().position(|m| m.id == id)
    }

    fn info(&self, row: &Row) -> RowInfo {
        let mut info = RowInfo::default();
        let mut groups = Vec::new();
        walk_row(
            row,
            &mut |e| match e {
                Entry::Message(id) => {
                    info.tokens.push(id.clone());
                    if let Some(i) = self.pos(id) {
                        info.msgs.push(i);
                        if let Some(s) = &self.vis[i].shell_id {
                            info.tokens.push(s.clone());
                        }
                    }
                }
                Entry::Part(r) => {
                    info.tokens.push(r.part.clone());
                    if let Some(i) = self.pos(&r.message) {
                        info.msgs.push(i);
                        if let Some(Content::Tool(t)) =
                            transcript::resolve_part(&self.vis[i], &r.part)
                            && let Some(meta) = &t.state.metadata
                        {
                            for k in ["shellID", "sessionID", "sessionId"] {
                                if let Some(s) = meta.get(k).and_then(|v| v.as_str()) {
                                    info.tokens.push(s.to_string());
                                }
                            }
                        }
                    }
                }
                Entry::Footer(id) => {
                    if let Some(i) = self.pos(id) {
                        // The footer's duration and speed read the whole turn.
                        let lo = match transcript::turn_bounds(self.vis, i, self.legacy) {
                            Some(s) => s.min(i),
                            None if self.tps => 0,
                            None => i,
                        };
                        info.msgs.extend(lo..=i);
                        if let Some(r) = &self.vis[i].retry {
                            info.retries.push(r.at);
                        }
                    }
                }
                Entry::TurnUsage(ids) => info.msgs.extend(ids.iter().filter_map(|id| self.pos(id))),
                Entry::CompactionQueued(_) => {}
            },
            &mut |kind, children, level| groups.push(transcript::group_id(kind, children, level)),
        );
        info.groups = groups;
        info
    }

    fn deps(&self, info: &RowInfo) -> u64 {
        let v = self.view;
        let mut h = DefaultHasher::new();
        let mut exp: Vec<(&String, &bool)> = v
            .expanded
            .iter()
            .filter(|(k, _)| {
                match k
                    .strip_prefix("error:")
                    .or_else(|| k.strip_prefix("shell:"))
                    .or_else(|| k.strip_prefix("tool:"))
                {
                    Some(id) => info.tokens.iter().any(|t| t == id),
                    None => info.groups.iter().any(|g| g == *k),
                }
            })
            .collect();
        exp.sort();
        exp.hash(&mut h);
        v.reply_epoch.hash(&mut h);
        for t in &info.tokens {
            (v.permission_tool.as_deref() == Some(t.as_str())).hash(&mut h);
            v.pending_inputs.get(t).hash(&mut h);
            v.shells.contains(t).hash(&mut h);
            v.shell_output.get(t).hash(&mut h);
            v.running.contains(t).hash(&mut h);
        }
        h.finish()
    }

    fn time(&self, info: &RowInfo) -> u64 {
        if info.retries.is_empty() {
            return 0;
        }
        let mut h = DefaultHasher::new();
        for at in &info.retries {
            transcript::retry_secs(*at, self.now).hash(&mut h);
        }
        h.finish()
    }

    fn fingerprint(&self, row: &Row, info: &RowInfo, deps: u64, time: u64) -> u64 {
        let mut h = DefaultHasher::new();
        row.hash(&mut h);
        for &i in &info.msgs {
            (&self.vis[i].id, self.vis[i].rev.0).hash(&mut h);
        }
        (deps, time).hash(&mut h);
        h.finish()
    }

    /// Like the fingerprint, but parts are hashed by content, so a row whose message changed
    /// elsewhere (another part streaming) keeps its key.
    fn content_key(&self, row: &Row, info: &RowInfo, deps: u64, time: u64) -> u64 {
        let mut h = DefaultHasher::new();
        row.hash(&mut h);
        (deps, time).hash(&mut h);
        let mut parts_only = true;
        walk_row(
            row,
            &mut |e| match e {
                Entry::Part(r) => {
                    if let Some(i) = self.pos(&r.message) {
                        let m = &self.vis[i];
                        (&m.id, &m.kind, m.time.created, m.time.completed).hash(&mut h);
                        match transcript::resolve_part(m, &r.part) {
                            Some(p) => hash_ser(p, &mut h),
                            None => 0u8.hash(&mut h),
                        }
                    }
                }
                Entry::CompactionQueued(_) => {}
                _ => parts_only = false,
            },
            &mut |_, _, _| {},
        );
        if !parts_only {
            for &i in &info.msgs {
                (&self.vis[i].id, self.vis[i].rev.0).hash(&mut h);
            }
        }
        h.finish()
    }

    fn candidate(&self, row: &Row) -> Option<(String, bool)> {
        let (id, user) = match row {
            Row::Entry(Entry::Message(id)) => {
                let m = self.pos(id).map(|i| &self.vis[i])?;
                if m.kind != "user" || m.text_str().trim().is_empty() {
                    return None;
                }
                (m.id.clone(), true)
            }
            Row::Entry(Entry::Part(r)) => (r.message.clone(), false),
            Row::Entry(Entry::Footer(id)) => (id.clone(), false),
            Row::Group { children, .. } => {
                fn first(nodes: &[Node]) -> Option<&String> {
                    for n in nodes {
                        match n {
                            Node::Entry(Entry::Part(r)) => return Some(&r.message),
                            Node::Group { children, .. } => {
                                if let Some(m) = first(children) {
                                    return Some(m);
                                }
                            }
                            _ => {}
                        }
                    }
                    None
                }
                (first(children)?.clone(), false)
            }
            _ => return None,
        };
        if user
            || self
                .pos(&id)
                .is_some_and(|i| self.vis[i].kind == "assistant" && has_text(&self.vis[i]))
        {
            Some((id, user))
        } else {
            None
        }
    }

    pub(super) fn render(&mut self, row: &Row) -> (Vec<SLine>, Vec<(String, Option<String>)>) {
        self.stats.rendered += 1;
        let app = self.app;
        let env = self.env.get_or_init(|| app.transcript_env(self.sid));
        let label = |id: &str| app.session_link_label(id);
        let links = SessionLinks::new(&label);
        let mut ctx = app.transcript_ctx(
            env,
            self.vis,
            self.width,
            Some(self.index),
            Some(self.legacy),
        );
        ctx.links = Some(&links);
        let lines = transcript::render_row(&ctx, row, self.light);
        (lines, links.take())
    }

    pub(super) fn label(&self, id: &str) -> Option<String> {
        self.app.session_link_label(id)
    }

    /// A kept row that shows a session whose label changed: render it again. Returns whether its
    /// lines changed.
    pub(super) fn relink(&mut self, c: &mut CRow) -> bool {
        let (lines, links) = self.render(&c.row);
        c.links = links;
        if c.lines.as_ref() == Some(&lines) {
            return false;
        }
        c.lines = Some(lines);
        true
    }

    /// A row of a rebuilt part of the list: reuse an old row by fingerprint or content key.
    pub(super) fn refresh(&mut self, row: Row, pool: &mut Pool) -> CRow {
        let info = self.info(&row);
        let deps = self.deps(&info);
        let time = self.time(&info);
        let fp = self.fingerprint(&row, &info, deps, time);
        if let Some(mut c) = pool.by_fp(fp) {
            c.info = info;
            return c;
        }
        let key = self.content_key(&row, &info, deps, time);
        // Rendering is deferred (see `sync`); identical content keeps its lines.
        let (lines, links) = pool
            .by_key(key)
            .map(|c| (c.lines, c.links))
            .unwrap_or_default();
        let cand = self.candidate(&row);
        CRow {
            row,
            info,
            links,
            fp,
            key,
            deps,
            time,
            lines,
            cand,
            start: 0,
        }
    }

    /// A kept row: re-render it when its per-row state or countdown changed. Returns whether its
    /// lines changed.
    pub(super) fn revisit(&mut self, c: &mut CRow) -> bool {
        let deps = self.deps(&c.info);
        let time = self.time(&c.info);
        if deps == c.deps && time == c.time {
            return false;
        }
        c.deps = deps;
        c.time = time;
        c.fp = self.fingerprint(&c.row, &c.info, deps, time);
        c.key = self.content_key(&c.row, &c.info, deps, time);
        if c.lines.is_none() {
            return false;
        }
        self.relink(c)
    }
}
