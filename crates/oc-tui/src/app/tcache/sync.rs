//! Incremental sync of the cache against the session's rows, within the render budget.

use super::rows::{Cx, Pool, qualifies};
use super::{BuildKey, CRow, DepView, Env, NO_EXPANDED, RENDER_BUDGET, TranscriptCache, visible};
use crate::api::types::{Content, Message};
use crate::app::App;
use crate::ui::text::{SLine, Seg, fg};
use crate::ui::transcript::{self, Entry, Row};
use std::collections::HashSet;

impl TranscriptCache {
    pub(in crate::app) fn sync(&mut self, app: &App, sid: &str, width: usize, need: Option<usize>) {
        self.stats.syncs += 1;
        let now = app.now();
        let style = app.transcript_style(sid, width);
        if self.style != Some(style) {
            let (stats, budget) = (self.stats, self.budget);
            *self = TranscriptCache {
                style: Some(style),
                stats,
                budget,
                sid: sid.to_string(),
                width,
                ..Default::default()
            };
        }
        // Session links whose label changed since the last sync.
        let mut relabeled: HashSet<String> = HashSet::new();
        for (id, label) in self.links.iter_mut() {
            let now = app.session_link_label(id);
            if *label != now {
                *label = now;
                relabeled.insert(id.clone());
            }
        }
        let all = app.store.messages(sid);
        let pending = app
            .store
            .pending
            .get(sid)
            .map(|p| p.as_slice())
            .unwrap_or(&[]);
        let queued: HashSet<&str> = pending
            .iter()
            .filter(|i| i.kind == "user" && i.delivery == "queue")
            .map(|i| i.id.as_str())
            .collect();
        let boundary = app
            .store
            .session(sid)
            .and_then(|s| s.revert.as_ref().map(|r| r.message_id.clone()));
        let vis_cow = visible(all, &queued, boundary.as_deref());
        let vis: &[Message] = &vis_cow;
        let legacy = transcript::is_legacy(vis);
        let turn_tokens = app.config.turn_tokens().is_some();
        let verbosity = app.config.verbosity().to_string();
        let tps = app.config.tps();
        let inputs: HashSet<String> = pending
            .iter()
            .filter(|i| i.kind != "compaction")
            .map(|i| i.id.clone())
            .collect();
        let compactions: Vec<String> = pending
            .iter()
            .filter(|i| i.kind == "compaction")
            .map(|i| i.id.clone())
            .collect();
        let blocked: HashSet<String> = app
            .store
            .permissions
            .get(sid)
            .map(|l| {
                l.iter()
                    .filter_map(|p| p.tool_id().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let sorted = |s: &HashSet<String>| {
            let mut v: Vec<String> = s.iter().cloned().collect();
            v.sort();
            v
        };
        let build = BuildKey {
            inputs: sorted(&inputs),
            compactions: compactions.clone(),
            blocked: sorted(&blocked),
            turn_tokens,
            verbosity: verbosity.clone(),
            legacy,
            boundary: boundary.clone(),
        };
        let mut full = !self.built || self.build.as_ref() != Some(&build);
        if full {
            self.build = Some(build);
        }

        // First message whose revision changed, and running compactions (they reorder rows).
        let mut k = None;
        let mut running_compactions = Vec::new();
        for (i, m) in vis.iter().enumerate() {
            if k.is_none() && self.revs.get(i) != Some(&m.rev.0) {
                k = Some(i);
            }
            if m.kind == "compaction" && m.status.as_deref() == Some("running") {
                running_compactions.push(i);
            }
        }
        if k.is_none() && self.revs.len() != vis.len() {
            k = Some(vis.len());
        }

        let view = DepView {
            expanded: app
                .views
                .get(sid)
                .map(|v| &v.expanded)
                .unwrap_or(&NO_EXPANDED),
            permission_tool: app.permission_tool(sid),
            pending_inputs: app.pending_inputs(sid),
            shells: app.shell_ids(),
            shell_output: &app.shell_output,
            running: app.running_ids(),
        };
        let deps_changed = self.deps.as_ref().is_none_or(|d| !view.matches(d));
        if deps_changed {
            self.deps = Some(view.snapshot());
        }

        // Where to rebuild the row list from: (visible message index, row index).
        let mut from: Option<(usize, usize)> = None;
        if !full && let Some(k) = k {
            from = self.restart_for(k, vis, &inputs, &running_compactions, turn_tokens, legacy);
            if from.is_none() {
                full = true;
            }
        }
        if full {
            from = Some((0, 0));
            self.stats.full += 1;
        } else if from.is_some() {
            self.stats.partial += 1;
        }

        let mut index = std::mem::take(&mut self.index);
        if let Some((u, _)) = from {
            // Index of the rebuilt part (stale entries elsewhere are verified on use).
            if u == 0 {
                index.clear();
            }
            for (i, m) in vis.iter().enumerate().skip(u) {
                index.insert(m.id.clone(), i);
            }
            self.revs.truncate(u);
            self.revs.extend(vis[u..].iter().map(|m| m.rev.0));
        }
        let env_cell: std::cell::OnceCell<Env> = std::cell::OnceCell::new();
        let light = app.themes.effective_mode() == crate::theme::Mode::Light;
        let mut first_dirty = self.rows.len();
        {
            let mut cx = Cx {
                app,
                sid,
                width,
                vis,
                now,
                legacy,
                tps,
                view: &view,
                env: &env_cell,
                index: &index,
                light,
                stats: &mut self.stats,
            };
            if let Some((u, r)) = from {
                let rows = transcript::build_rows_with(
                    &vis[u..],
                    &inputs,
                    &compactions,
                    turn_tokens,
                    &verbosity,
                    &blocked,
                    legacy,
                );
                let old: Vec<CRow> = self.rows.drain(r..).collect();
                let mut pool = Pool::new(old);
                for row in rows {
                    let c = cx.refresh(row, &mut pool);
                    self.rows.push(c);
                }
                // Restart points of the rebuilt part.
                self.restarts.retain(|(mu, _)| *mu < u);
                for (ri, c) in self.rows.iter().enumerate().skip(r) {
                    if let Row::Entry(Entry::Message(id)) = &c.row
                        && let Some(i) = cx.pos(id)
                        && qualifies(vis, i, &inputs, turn_tokens, legacy)
                    {
                        self.restarts.push((i, ri));
                    }
                }
                self.timed.retain(|i| *i < r);
                self.timed.extend(
                    (r..self.rows.len()).filter(|i| !self.rows[*i].info.retries.is_empty()),
                );
                self.pending.retain(|i| *i < r);
                self.pending
                    .extend((r..self.rows.len()).filter(|i| self.rows[*i].lines.is_none()));
                first_dirty = r;
                self.hint_msg = vis
                    .iter()
                    .rposition(|m| m.kind == "assistant" && m.time.completed.is_none());
                self.revert_count = boundary
                    .as_ref()
                    .map(|b| {
                        all.iter()
                            .filter(|m| m.kind == "user" && m.id >= *b)
                            .count()
                    })
                    .unwrap_or(0);
            }
            // Rows kept from before whose per-row state or countdown changed.
            let kept = first_dirty;
            let candidates: Vec<usize> = if deps_changed {
                (0..kept).collect()
            } else {
                self.timed.iter().copied().filter(|i| *i < kept).collect()
            };
            for i in candidates {
                if cx.revisit(&mut self.rows[i]) {
                    first_dirty = first_dirty.min(i);
                }
            }
            // Rendered rows showing a session whose label changed (rows rendered in this sync
            // already show the current one).
            if !relabeled.is_empty() {
                for (i, c) in self.rows.iter_mut().enumerate() {
                    if c.lines.is_some()
                        && c.links
                            .iter()
                            .any(|(id, label)| relabeled.contains(id) && cx.label(id) != *label)
                        && cx.relink(c)
                    {
                        first_dirty = first_dirty.min(i);
                    }
                }
            }
        }
        if first_dirty < self.rows.len() || from.is_some() {
            self.layout_from = Some(self.layout_from.map_or(first_dirty, |l| l.min(first_dirty)));
        }

        // Trailing lines: the background-work hint (time-dependent) and the revert banner.
        self.extra.clear();
        let t = app.theme();
        if let Some(m) = self
            .hint_msg
            .and_then(|i| vis.get(i))
            .filter(|m| m.kind == "assistant" && m.time.completed.is_none())
        {
            let long = m.content.iter().any(|c| {
                matches!(c, Content::Tool(tp) if tp.state.status == "running"
                && transcript::canonical_tool(&tp.name) == "shell"
                && tp.time.ran.is_some_and(|r| now - r >= 3000))
            });
            if long {
                self.extra.push(SLine::blank());
                self.extra.push(SLine::new(vec![
                    Seg::new("   ", ratatui::style::Style::default()),
                    Seg::new("Press ", fg(t.text.muted)),
                    Seg::new(app.keybinds.shortcut("session.background"), fg(t.text.base)),
                    Seg::new(" to move running work to the background", fg(t.text.muted)),
                ]));
            }
        }
        if boundary.is_some() {
            let env = env_cell.get_or_init(|| app.transcript_env(sid));
            let ctx = app.transcript_ctx(env, vis, width, None, Some(legacy));
            let files = app
                .store
                .session(sid)
                .and_then(|s| s.revert.as_ref().and_then(|r| r.files.clone()))
                .unwrap_or_default();
            self.extra.push(SLine::blank());
            self.extra
                .extend(transcript::revert_banner(&ctx, self.revert_count, &files));
        }

        // Render what is still missing: the rows within `need` lines of the bottom, then more
        // bottom-up within the budget (everything when `need` is `None`).
        if !self.pending.is_empty() {
            let mut cx = Cx {
                app,
                sid,
                width,
                vis,
                now,
                legacy,
                tps,
                view: &view,
                env: &env_cell,
                index: &index,
                light,
                stats: &mut self.stats,
            };
            let deadline = std::time::Instant::now() + self.budget.unwrap_or(RENDER_BUDGET);
            let mut lowest = usize::MAX;
            if let Some(need) = need {
                let mut covered = self.extra.len();
                let mut i = self.rows.len();
                while i > 0 && covered < need {
                    i -= 1;
                    if self.rows[i].lines.is_none() {
                        let row = self.rows[i].row.clone();
                        let (lines, links) = cx.render(&row);
                        self.rows[i].lines = Some(lines);
                        self.rows[i].links = links;
                        lowest = lowest.min(i);
                    }
                    covered += self.rows[i].span();
                }
            }
            while let Some(&i) = self.pending.last() {
                if self.rows[i].lines.is_none() {
                    if need.is_some() && std::time::Instant::now() >= deadline {
                        break;
                    }
                    let row = self.rows[i].row.clone();
                    let (lines, links) = cx.render(&row);
                    self.rows[i].lines = Some(lines);
                    self.rows[i].links = links;
                    lowest = lowest.min(i);
                }
                self.pending.pop();
            }
            if lowest != usize::MAX {
                self.layout_from = Some(self.layout_from.map_or(lowest, |l| l.min(lowest)));
            }
        }
        for c in &self.rows {
            for (id, label) in &c.links {
                self.links
                    .entry(id.clone())
                    .or_insert_with(|| label.clone());
            }
        }
        self.index = index;
        self.built = true;
        self.complete = self.pending.is_empty();

        // Line starts and marks from the first changed row on (once every row is rendered).
        if self.complete
            && let Some(first_dirty) = self.layout_from.take()
        {
            let first_dirty = first_dirty.min(self.rows.len());
            let start = if first_dirty == 0 {
                0
            } else {
                self.rows[first_dirty - 1].start + self.rows[first_dirty - 1].span()
            };
            let cut = self.marks.partition_point(|(l, _, _)| *l < start);
            for (_, id, _) in self.marks.drain(cut..) {
                self.mark_ids.remove(&id);
            }
            let mut total = start;
            for c in &mut self.rows[first_dirty..] {
                c.start = total;
                if c.span() > 0
                    && let Some((id, user)) = &c.cand
                    && !self.mark_ids.contains(id)
                {
                    self.marks
                        .push((if *user { total + 1 } else { total }, id.clone(), *user));
                    self.mark_ids.insert(id.clone());
                }
                total += c.span();
            }
            self.body = total;
        }
    }

    /// The latest turn start at or before message `k` the row list can be rebuilt from.
    fn restart_for(
        &self,
        k: usize,
        vis: &[Message],
        inputs: &HashSet<String>,
        running: &[usize],
        turn_tokens: bool,
        legacy: bool,
    ) -> Option<(usize, usize)> {
        let &(u, r) = self
            .restarts
            .iter()
            .rev()
            .find(|(u, _)| *u <= k && *u < vis.len())?;
        if !qualifies(vis, u, inputs, turn_tokens, legacy) || running.iter().any(|i| *i < u) {
            return None;
        }
        if !matches!(self.rows.get(r).map(|c| &c.row), Some(Row::Entry(Entry::Message(id))) if *id == vis[u].id)
        {
            return None;
        }
        // Pending inputs are ordered last; one before `u` would move rows across the restart.
        if inputs.iter().any(|id| {
            self.index
                .get(id)
                .is_some_and(|&i| i < u && vis.get(i).is_some_and(|m| &m.id == id))
        }) {
            return None;
        }
        Some((u, r))
    }
}
