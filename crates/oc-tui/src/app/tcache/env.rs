//! `App` accessors that feed the transcript cache: session link labels, render environment and context, sync entry points, and marks.

use super::{Env, NO_EXPANDED, hash_ser};
use crate::api::types::{Message, ModelInfo, Rev};
use crate::app::App;
use crate::ui::transcript::RCtx;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

impl App {
    /// `labelOf` in `ui/session-link.ts`: the label a session ID links with, or `None` to keep it a
    /// plain ID (the current session, archived sessions, and sessions not loaded).
    pub fn session_link_label(&self, id: &str) -> Option<String> {
        if self.session_id() == Some(id) {
            return None;
        }
        self.store
            .session(id)
            .filter(|s| s.time.archived.is_none())
            .map(|s| s.display_label())
    }

    /// Load the sessions that mentioned IDs refer to, once each; a miss marks the session missing.
    pub(in crate::app) fn lookup_session_links<'a>(
        &mut self,
        ids: impl IntoIterator<Item = &'a String>,
    ) {
        let wanted: Vec<String> = ids
            .into_iter()
            .filter(|id| {
                self.store.session(id).is_none()
                    && !self.store.is_missing(id)
                    && !self.store.loaded.contains(&format!("session:{id}"))
                    && !self.link_lookups.contains(*id)
            })
            .cloned()
            .collect();
        for id in wanted {
            self.link_lookups.insert(id.clone());
            self.fetch_session(&id);
        }
    }

    /// Models of the current location, borrowed.
    pub fn models_ref(&self) -> &[ModelInfo] {
        self.loc().and_then(|l| l.models.as_deref()).unwrap_or(&[])
    }

    pub(super) fn permission_tool(&self, sid: &str) -> Option<String> {
        if self.autoaccept {
            return None;
        }
        self.store
            .permissions
            .get(sid)
            .and_then(|l| l.first())
            .and_then(|p| p.tool_id())
            .map(|s| s.to_string())
    }

    pub(super) fn pending_inputs(&self, sid: &str) -> HashMap<String, String> {
        self.store
            .pending
            .get(sid)
            .map(|p| {
                p.iter()
                    .filter(|i| i.kind == "user")
                    .map(|i| (i.id.clone(), i.delivery.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn shell_ids(&self) -> HashSet<String> {
        self.store
            .locations
            .values()
            .flat_map(|l| l.shells.iter().map(|s| s.id.clone()))
            .collect()
    }

    pub(super) fn running_ids(&self) -> HashSet<String> {
        self.store
            .active
            .iter()
            .filter(|(_, v)| **v)
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub(in crate::app) fn transcript_env(&self, sid: &str) -> Env<'_> {
        Env {
            models: self.models_ref(),
            colors: self.agent_colors(),
            expanded: self
                .views
                .get(sid)
                .map(|v| &v.expanded)
                .unwrap_or(&NO_EXPANDED),
            permission_tool: self.permission_tool(sid),
            pending_inputs: self.pending_inputs(sid),
            shells: self.shell_ids(),
            running: self.running_ids(),
            session_agent: self.store.session(sid).and_then(|s| s.agent.clone()),
            home: self.location_dir(),
            // Cached by ensure_reply_checks (fingerprint + checks epoch); empty until the
            // mutable sync entry has refreshed it for this session.
            reply_media: self
                .reply_cache
                .get(sid)
                .map(|(_, items)| items.clone())
                .unwrap_or_default(),
        }
    }

    pub(in crate::app) fn transcript_ctx<'a>(
        &'a self,
        env: &'a Env<'a>,
        messages: &'a [Message],
        width: usize,
        index: Option<&'a HashMap<String, usize>>,
        legacy: Option<bool>,
    ) -> RCtx<'a> {
        RCtx {
            theme: self.theme(),
            syntax: &self.syntax,
            thinking_syntax: &self.thinking_syntax,
            config: &self.config,
            width,
            term_width: self.size.0 as usize,
            models: env.models,
            messages,
            session_agent: env.session_agent.as_deref(),
            agent_colors: &env.colors,
            default_agent_color: self.default_agent_color(),
            expanded: env.expanded,
            permission_tool: env.permission_tool.as_deref(),
            pending_inputs: &env.pending_inputs,
            now: self.now(),
            animations: self.config.animations(),
            redo_key: self.keybinds.shortcut("session.redo"),
            running_shells: &env.shells,
            shell_output: &self.shell_output,
            running_sessions: &env.running,
            home: Some(env.home.clone()),
            reply_media: &env.reply_media,
            index,
            legacy,
            providers: self
                .loc()
                .and_then(|l| l.providers.as_deref())
                .unwrap_or(&[]),
            usage: self.usage_info(),
            models_key: self.models_key(),
            links: None,
            image_height: self.session_image_height(),
            tool_images: std::cell::Cell::new(true),
            images_outside: std::cell::Cell::new(false),
        }
    }

    /// Hash of everything that affects every row.
    pub(super) fn transcript_style(&self, sid: &str, width: usize) -> u64 {
        let mut h = DefaultHasher::new();
        sid.hash(&mut h);
        width.hash(&mut h);
        self.size.0.hash(&mut h);
        // Transcript image strips are a quarter of the terminal height.
        self.session_image_height().hash(&mut h);
        self.themes.epoch.hash(&mut h);
        self.style_epoch.hash(&mut h);
        (self.themes.effective_mode() == crate::theme::Mode::Light).hash(&mut h);
        hash_ser(&self.config.raw, &mut h);
        for m in self.models_ref() {
            (&m.provider_id, &m.id, &m.name).hash(&mut h);
        }
        let mut colors: Vec<(String, crate::theme::Rgba)> =
            self.agent_colors().into_iter().collect();
        colors.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, c) in &colors {
            (k, c.r, c.g, c.b, c.a, c.src).hash(&mut h);
        }
        let d = self.default_agent_color();
        (d.r, d.g, d.b, d.a, d.src).hash(&mut h);
        self.store
            .session(sid)
            .and_then(|s| s.agent.as_deref())
            .hash(&mut h);
        self.location_dir().hash(&mut h);
        // The usage-limit notices read the providers, the workspace name and the `model.list` key.
        for p in self
            .loc()
            .and_then(|l| l.providers.as_deref())
            .unwrap_or(&[])
        {
            (&p.id, &p.integration_id).hash(&mut h);
        }
        self.usage_info()
            .and_then(|u| u.workspace.name.as_deref())
            .hash(&mut h);
        self.models_key().hash(&mut h);
        h.finish()
    }

    /// Bring the transcript cache up to date for session `sid` at `width` columns, rendering
    /// every row.
    pub fn transcript_sync(&mut self, sid: &str, width: usize) {
        self.transcript_sync_need(sid, width, None);
    }

    /// Like [`App::transcript_sync`], but with `Some(n)` only the rows within `n` lines of the bottom
    /// must be rendered; more are rendered within [`RENDER_BUDGET`].
    pub fn transcript_sync_need(&mut self, sid: &str, width: usize, need: Option<usize>) {
        self.ensure_reply_checks(sid);
        if let Some(list) = self.store.messages.get_mut(sid) {
            for m in list.iter_mut().filter(|m| m.rev.0 == 0) {
                m.rev = Rev::next();
            }
        }
        let mut cache = std::mem::take(&mut self.tcache);
        cache.sync(self, sid, width, need);
        let unlabeled: Vec<String> = cache
            .links
            .iter()
            .filter(|(_, l)| l.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        self.tcache = cache;
        self.lookup_session_links(&unlabeled);
    }

    /// Finish rendering the current session's transcript (line count and marks become valid).
    pub fn transcript_complete(&mut self) {
        if let Some(sid) = self.session_id().map(str::to_string)
            && self.tcache.sid == sid
        {
            if !self.tcache.complete {
                let w = self.tcache.width;
                self.transcript_sync(&sid, w);
            }
            self.transcript_lines =
                self.tcache.len() + self.views.get(&sid).map(|v| v.nav_slack).unwrap_or(0);
        }
    }

    /// The current session's transcript still has rows to render (keep drawing frames).
    pub fn transcript_pending(&self) -> bool {
        !self.tcache.complete
            && !self.tcache.sid.is_empty()
            && self.session_id() == Some(self.tcache.sid.as_str())
    }

    /// Marks of the last synced transcript: (line, message id, user).
    pub fn transcript_marks(&self) -> &[(usize, String, bool)] {
        self.tcache.marks()
    }

    /// Find a message mark without rendering the whole transcript: rows are rendered bottom-up,
    /// further each round, until `pick` decides from the marks counted from the bottom (see
    /// [`TranscriptCache::marks_from_bottom`]); `pick` returns `None` to ask for more rows.
    /// `None` when the transcript is (or became) complete, where the top-based marks apply.
    pub(in crate::app) fn find_mark_from_bottom<T>(
        &mut self,
        mut pick: impl FnMut(&[(usize, String, bool)]) -> Option<T>,
    ) -> Option<T> {
        let sid = self.session_id()?.to_string();
        if self.tcache.sid != sid {
            return None;
        }
        let width = self.tcache.width;
        let h = self.transcript_rect.height as usize;
        let mut need = self
            .views
            .get(&sid)
            .map(|v| v.scroll_from_bottom)
            .unwrap_or(0)
            + 2 * h.max(1);
        loop {
            if self.tcache.is_complete() {
                return None;
            }
            if let Some(found) = pick(&self.tcache.marks_from_bottom()) {
                return Some(found);
            }
            self.transcript_sync_need(&sid, width, Some(need));
            need = need.saturating_mul(2);
        }
    }
}
