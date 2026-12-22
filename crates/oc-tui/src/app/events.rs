//! Server event handling, connection and mount follow-ups, the tick, and theme reloads.

use super::{App, Route, Toast, goal};
use crate::api::sse::{ConnStatus, SseMsg};
use crate::api::types::Event;
use crate::theme::SyntaxStyle;
use crate::util::locale::now_ms;
use serde_json::Value;
use std::time::{Duration, Instant};

impl App {
    pub fn on_sse(&mut self, msg: SseMsg) {
        match msg {
            SseMsg::Status { status, .. } => {
                if status != self.connection {
                    self.connection_since = Instant::now();
                }
                self.connection = status;
                if status == ConnStatus::Connected && !self.ever_connected {
                    self.ever_connected = true;
                }
                self.dirty = true;
            }
            SseMsg::Event(ev) => self.on_event(*ev),
        }
    }

    pub fn on_event(&mut self, ev: Event) {
        let was_connected = ev.kind == "server.connected";
        let current_deleted = ev.kind == "session.deleted" && ev.session_id() == self.session_id();
        let deleted_title = if current_deleted {
            self.session().and_then(|s| s.title.clone())
        } else {
            None
        };
        let fx = self.store.apply(&ev);
        self.run_effects(fx);
        self.turn_event(&ev);
        self.dirty = true;
        if was_connected {
            self.on_connected();
        }
        let matches_dir = ev.location.as_ref().is_none_or(|l| {
            l.directory == self.location_dir() || l.directory == self.opts.directory
        });
        match ev.kind.as_str() {
            "tui.toast.show" if matches_dir => {
                let d = &ev.data;
                let mut t = Toast::new(
                    d.get("variant").and_then(|v| v.as_str()).unwrap_or("info"),
                    d.get("message").and_then(|v| v.as_str()).unwrap_or(""),
                );
                if let Some(title) = d.get("title").and_then(|v| v.as_str()) {
                    t.title = Some(title.into());
                }
                if let Some(dur) = d.get("duration").and_then(|v| v.as_u64()) {
                    t.duration = dur;
                }
                self.toast(t);
            }
            "tui.command.execute" if matches_dir => {
                if let Some(cmd) = ev.data.get("command").and_then(|v| v.as_str()) {
                    self.run_command(cmd, None);
                }
            }
            "tui.session.select" if matches_dir => {
                if let Some(id) = ev.data.get("sessionID").and_then(|v| v.as_str()) {
                    self.navigate(Route::Session(id.to_string()));
                }
            }
            "plugin.updated" => self.plugins_updated(),
            "tui.prompt.append" if matches_dir => {
                if let Some(text) = ev.data.get("text").and_then(|v| v.as_str()) {
                    self.editor.insert(text);
                    self.editor.buffer_end();
                }
            }
            "session.deleted" if current_deleted => {
                self.navigate(Route::Home);
                let msg = match deleted_title {
                    Some(t) => format!("Session \"{t}\" was deleted"),
                    None => "The current session was deleted".to_string(),
                };
                self.info(&msg);
            }
            "session.renamed" => {
                if ev.session_id() == self.session_id() {
                    self.epilogue_update();
                }
            }
            "permission.asked" => {
                if self.autoaccept {
                    let sid = ev.session_id().unwrap_or("").to_string();
                    let rid = ev.str("id").unwrap_or("").to_string();
                    let c = self.client.clone();
                    self.spawn(
                        async move { c.permission_reply(&sid, &rid, "once", None).await },
                        |_, _| {},
                    );
                } else {
                    crate::attention::notify(self, "permission", "Permission needs input", None);
                }
            }
            "form.created" => {
                let title = ev
                    .data
                    .pointer("/form/title")
                    .and_then(|t| t.as_str())
                    .map(|s| s.to_string());
                crate::attention::notify(
                    self,
                    "question",
                    "Input needs response",
                    title.as_deref(),
                );
            }
            "session.execution.succeeded" | "session.execution.interrupted" => {
                if ev.kind == "session.execution.succeeded"
                    && let Some(sid) = ev.session_id()
                {
                    let sid = sid.to_string();
                    self.usage_turn_ended(&sid);
                }
                let child = ev
                    .session_id()
                    .and_then(|s| self.store.session(s))
                    .is_some_and(|s| s.parent_id.is_some());
                // A running subagent's report wakes the session again, so it isn't done yet. Only direct
                // children count (`hasRunningChild`); subagent sounds stay as they were.
                if ev.kind == "session.execution.succeeded"
                    && !child
                    && let Some(sid) = ev.session_id()
                    && self.store.family_of(sid).iter().any(|c| {
                        c != sid
                            && self.store.session(c).and_then(|s| s.parent_id.as_deref())
                                == Some(sid)
                            && self.store.status(c) == "running"
                    })
                {
                    return;
                }
                crate::attention::notify(
                    self,
                    if child { "subagent_done" } else { "done" },
                    "Session done",
                    None,
                );
            }
            "session.execution.failed" => {
                let msg = ev
                    .data
                    .pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Session failed")
                    .to_string();
                // Free-limit, Go-limit and Go-access notices replace the toast and the notification.
                let free_limit = matches!(
                    ev.data.pointer("/error/type").and_then(|t| t.as_str()),
                    Some("provider.free-limit" | "provider.go-limit" | "provider.go-access")
                );
                if !free_limit {
                    crate::attention::notify(self, "error", &msg, None);
                    if ev
                        .session_id()
                        .and_then(|s| self.store.session(s))
                        .is_none_or(|s| s.parent_id.is_none())
                    {
                        self.toast(Toast::new("error", msg).title("Session failed"));
                    }
                }
            }
            "session.step.failed" => self.free_limit_hit(&ev),
            goal::CHANGED => self.goal_event(&ev.data),
            "credential.switched" => {
                // The active credential moved to the front: an open account manager follows.
                let dirs: Vec<String> = self.store.locations.keys().cloned().collect();
                for dir in dirs {
                    self.integration_catalog_changed(&dir);
                }
            }
            // `promptPulses`: a prompt queued into a tabbed session in the background flashes its tab.
            "session.inbox.enqueued"
                if self.config.tabs_enabled()
                    && ev.data.pointer("/item/type").and_then(|t| t.as_str()) == Some("user") =>
            {
                if let Some(sid) = ev.session_id() {
                    let root = self.store.root(sid);
                    let current = self.session_id().map(|s| self.store.root(s));
                    if current.as_deref() != Some(root.as_str()) && self.tabs.contains(&root) {
                        *self.prompt_pulses.entry(root).or_default() += 1;
                    }
                }
            }
            // `persistent-pty.updated` (2.2.5): a rename from another client refreshes the terminal titles.
            "persistent-pty.added" | "persistent-pty.removed" | "persistent-pty.updated" => {
                if let Some(sid) = ev.session_id() {
                    let sid = sid.to_string();
                    if self.terminal_lists.contains_key(&sid) {
                        self.refresh_terminals(&sid);
                    }
                }
            }
            "mcp.status.changed" => {}
            _ => {}
        }
    }

    fn on_connected(&mut self) {
        self.sync_location();
        self.goal_reconnected();
        let c = self.client.clone();
        self.spawn(async move { c.info().await }, |app, r| {
            app.terminals_available = match r {
                Ok(info) => {
                    info.pointer("/capabilities/persistentPty") != Some(&Value::Bool(false))
                }
                Err(_) => false,
            };
            if app.terminals_available
                && let Some(sid) = app.session_id().map(|s| s.to_string())
            {
                app.refresh_terminals(&sid);
            }
        });
        if let Some(id) = self.session_id().map(|s| s.to_string()) {
            self.store.loaded.retain(|k| !k.ends_with(&id));
            self.sync_session(&id);
        }
        // Initial session list for the session list dialog and tabs.
        let c = self.client.clone();
        let dir = self.opts.directory.clone();
        self.spawn(
            async move {
                c.session_list(&[
                    ("limit", "50".into()),
                    ("order", "desc".into()),
                    ("parentID", "null".into()),
                    ("directory", dir),
                ])
                .await
            },
            |app, r| {
                if let Ok(page) = r {
                    for s in page.data {
                        if !app.store.sessions.contains_key(&s.id) {
                            app.store.remember(s);
                        }
                    }
                    app.dirty = true;
                }
            },
        );
        for t in self.tabs.clone() {
            if !self.store.sessions.contains_key(&t) {
                self.fetch_session(&t);
            }
        }
        self.post_mount();
    }

    /// `--continue` / `--session --fork` post-mount navigation (once).
    pub(super) fn post_mount(&mut self) {
        if self.prompt_sent {
            return;
        }
        self.prompt_sent = true;
        // Release highlights once after an update (none are embedded; the version is recorded).
        if self.claim_highlights() {
            self.dirty = true;
        }
        if let Some(m) = &self.opts.model
            && !m.contains('/')
        {
            let m = m.clone();
            self.toast(Toast::new("warning", format!("Invalid model format: {m}")).duration(3000));
        }
        if self.opts.continue_last {
            let c = self.client.clone();
            let dir = self.opts.directory.clone();
            let fork = self.opts.fork;
            self.spawn(
                async move {
                    let page = c
                        .session_list(&[
                            ("limit", "1".into()),
                            ("order", "desc".into()),
                            ("parentID", "null".into()),
                            ("archived", "false".into()),
                            ("directory", dir),
                        ])
                        .await?;
                    let Some(first) = page.data.into_iter().next() else {
                        return Ok(None);
                    };
                    if fork {
                        return Ok(Some(c.session_fork(&first.id, None).await?));
                    }
                    Ok(Some(first))
                },
                |app, r| {
                    app.resolving = false;
                    app.dirty = true;
                    match r {
                        Ok(Some(s)) => {
                            let id = s.id.clone();
                            app.store.remember(s);
                            app.navigate(Route::Session(id));
                        }
                        Ok(None) => {}
                        Err(e) => app.toast_error(&e),
                    }
                },
            );
        } else if let (Some(id), true) = (self.opts.session.clone(), self.opts.fork) {
            let c = self.client.clone();
            self.spawn(
                async move { c.session_fork(&id, None).await },
                |app, r| {
                    app.resolving = false;
                    app.dirty = true;
                    match r {
                        Ok(s) => {
                            let id = s.id.clone();
                            app.store.remember(s);
                            app.navigate(Route::Session(id));
                        }
                        Err(e) => app.toast_error(&e),
                    }
                },
            );
        } else {
            self.resolving = false;
        }
    }

    /// Periodic work: toasts, leader timeout, interrupt reset, shell polling.
    pub fn tick(&mut self) {
        self.frame += 1;
        let now = Instant::now();
        let interval = crate::app::media::frame_interval();
        if self
            .video_last_frame
            .is_none_or(|last| now.duration_since(last) >= interval)
        {
            let elapsed = self
                .video_last_frame
                .map_or(interval, |last| now.duration_since(last));
            self.video_last_frame = Some(now);
            let viewer = self
                .dialogs
                .last_mut()
                .and_then(|d| match &mut d.body {
                    crate::ui::dialog::Body::Media(v) => Some(v.as_mut()),
                    _ => None,
                })
                .or(self.pip_media.as_mut());
            if let Some(viewer) = viewer
                && viewer.playing
                && viewer
                    .items
                    .get(viewer.index)
                    .is_some_and(|item| item.kind == crate::app::media::MediaKind::Video)
            {
                let next = viewer
                    .position_ms
                    .saturating_add(elapsed.as_millis() as u64);
                if let Some(duration) = viewer.duration_ms.filter(|duration| *duration > 0)
                    && next >= duration
                {
                    if viewer.looping {
                        viewer.position_ms = next % duration;
                    } else {
                        viewer.position_ms = duration.saturating_sub(1);
                        viewer.playing = false;
                    }
                } else {
                    viewer.position_ms = next;
                }
                viewer.invalidate_frame();
                self.dirty = true;
            }
        }
        self.reconcile_media_audio();
        self.watch_config();
        self.usage_tick();
        self.goal_tick();
        if let Some(t) = &self.toast
            && let Some(shown) = t.shown
            && shown.elapsed() >= Duration::from_millis(t.duration)
        {
            self.toast = None;
            if !self.toast_queue.is_empty() {
                let next = self.toast_queue.remove(0);
                self.toast(next);
            }
            self.dirty = true;
        }
        if let Some(d) = self.pending_deadline
            && Instant::now() >= d
        {
            self.pending_keys.clear();
            self.pending_deadline = None;
            self.dirty = true;
        }
        if let Some(at) = self.interrupt_at
            && at.elapsed() >= Duration::from_millis(5000)
        {
            self.interrupt = 0;
            self.interrupt_at = None;
            self.dirty = true;
        }
        self.turn_tick();
        if self.theme_needs_reload() {
            self.reload_theme();
        }
    }

    fn theme_needs_reload(&self) -> bool {
        false
    }

    pub fn reload_theme(&mut self) {
        self.style_epoch += 1;
        self.syntax = SyntaxStyle::from_theme(&self.themes.current);
        self.thinking_syntax = SyntaxStyle::muted(&self.themes.current);
        let errors = std::mem::take(&mut self.themes.errors);
        for (name, msg) in errors {
            self.toast(Toast::new("error", msg).title(format!("Failed to load theme: {name}")));
        }
        self.dirty = true;
    }

    pub fn set_theme(&mut self, name: &str, persist: bool) -> bool {
        if !self.themes.set(name) {
            return false;
        }
        if persist {
            self.config
                .set("theme.name", Some(Value::String(name.into())));
        }
        self.reload_theme();
        true
    }

    /// Whether any animation needs periodic redraws.
    pub fn animating(&self) -> bool {
        self.running()
            || self.inline_video_active
            || self.pip_media.as_ref().is_some_and(|v| v.playing)
            || self
                .dialogs
                .last()
                .is_some_and(|d| matches!(&d.body, crate::ui::dialog::Body::Media(v) if v.playing))
            || self.toast.is_some()
            || self.pending_deadline.is_some()
            || self.connection != ConnStatus::Connected
            || self.migration.is_some()
            || self.store.active.values().any(|v| *v)
            || !self.busy.is_empty()
            || self.transcript_pending()
            || self.tab_fx_animating()
            || self.sidebar_slide_animating()
            || self.view_retry.0.is_some()
            || self.dialogs.last().is_some_and(|d| match &d.body {
                crate::ui::dialog::Body::GoUpsell(g) => crate::ui::go_upsell::animating(
                    g,
                    ratatui::layout::Rect::new(0, 0, self.size.0, self.size.1),
                ),
                _ => false,
            })
    }

    pub fn spinner_frame(&self) -> &'static str {
        let i = (self.start.elapsed().as_millis() / 80) as usize % 10;
        crate::ui::text::SPINNER_FRAMES[i]
    }

    pub fn now(&self) -> i64 {
        self.clock.unwrap_or_else(now_ms)
    }
}
