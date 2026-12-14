//! Keyboard/mouse/paste dispatch (spec §5.7–5.8), prompt submission (§4.9), autocomplete (§4.7),
//! permission (§2.8) and form (§2.9) interaction.

use super::{AcItem, App, Autocomplete, FormUi, PermissionUi, Route, Toast};
use crate::api::types::*;
use crate::keymap::{Match, Stroke};
use crate::ui::dialog::{self, Body, DialogHit, Outcome};
use crate::ui::form as F;
use crate::ui::prompt::ChipKind;
use crate::ui::text::Click;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod autocomplete;
mod dialogs;
mod forms;
mod keys;
mod mouse;
mod paste;
mod permission;
mod scroll;
mod submit;

/// Global-mode command ids (active in every mode).
const GLOBAL: &[&str] = &[
    "session.sidebar.toggle",
    "pane.focus.left",
    "pane.focus.right",
    "terminal.select",
    "terminal.toggle",
    "terminal.close",
    "session.new",
    "session.list",
    "open.menu",
    // Global since 2.2.7, so Ctrl+Z also suspends while a dialog or form is open.
    "terminal.suspend",
    "session.tab.next",
    "session.tab.previous",
    "session.tab.next_unread",
    "session.tab.previous_unread",
    "session.tab.close",
    "session.tab.reopen",
    "session.page.up",
    "session.page.down",
    "session.line.up",
    "session.line.down",
    "session.half.page.up",
    "session.half.page.down",
    "session.aside",
    "plugins.list",
];

/// Base-mode command ids, in precedence order (session route, prompt, app).
const BASE: &[&str] = &[
    "session.queued_prompts",
    "session.interrupt",
    "session.background",
    "prompt.queue",
    "prompt.history.previous",
    "prompt.history.next",
    "prompt.clear",
    "prompt.paste",
    "prompt.editor",
    "prompt.images.view",
    "session.timeline",
    "session.rename",
    "session.compact",
    "session.undo",
    "session.redo",
    "session.export",
    "messages.copy",
    "session.child.first",
    "session.parent",
    "session.first",
    "session.last",
    "session.messages_last_user",
    "command.palette.show",
    "model.list",
    "model.cycle_recent",
    "model.cycle_recent_reverse",
    "model.cycle_favorite",
    "model.cycle_favorite_reverse",
    "agent.list",
    "agent.cycle",
    "agent.cycle.reverse",
    "variant.cycle",
    "variant.list",
    "speed.cycle",
    "speed.list",
    "mcp.list",
    "provider.connect",
    "opencode.settings",
    "opencode.status",
    "opencode.debug",
    "theme.switch",
    "theme.switch_mode",
    "theme.mode.lock",
    "help.show",
    "docs.open",
    "app.toggle.animations",
    "app.toggle.file_context",
    "app.toggle.diffwrap",
    "app.toggle.paste_summary",
    "terminal.title.toggle",
    "session.toggle.thinking",
    "session.toggle.scrollbar",
    "session.toggle.exploration_grouping",
    "session.verbosity.cycle",
    "session.share",
    "session.copy",
    "session.copy.id",
    "session.fork",
    "session.message.next",
    "session.message.previous",
    "session.message.user.next",
    "session.message.user.previous",
    "app.exit",
];

const INPUT: &[&str] = &[
    "input.submit",
    "input.newline",
    "input.move.left",
    "input.move.right",
    "input.move.up",
    "input.move.down",
    "input.line.home",
    "input.line.end",
    "input.visual.line.home",
    "input.visual.line.end",
    "input.buffer.home",
    "input.buffer.end",
    "input.delete.line",
    "input.delete.to.line.end",
    "input.delete.to.line.start",
    "input.backspace",
    "input.delete",
    "input.undo",
    "input.redo",
    "input.word.forward",
    "input.word.backward",
    "input.delete.word.forward",
    "input.delete.word.backward",
];

impl App {
    fn prompt_width(&self) -> usize {
        let w = self.size.0 as usize;
        let pad = if w < 44 { 1 } else { 2 };
        let base = if self.session_id().is_some() {
            w.saturating_sub(if w < 44 { 2 } else { 4 })
        } else {
            w.min(75 + 4).saturating_sub(4).min(75)
        };
        base.saturating_sub(1 + pad * 2).max(1)
    }

    pub(super) fn prompt_active(&self) -> bool {
        !self.panel_has_focus()
            && !self.composer_open()
            && self.dialogs.is_empty()
            && self.permission_ui.is_none()
            && self.form_ui.is_none()
            && self.active_permission().is_none()
            && self.active_form().is_none()
            && self.location_missing().is_none()
    }

    pub fn active_permission(&self) -> Option<PermissionRequest> {
        if self.autoaccept {
            return None;
        }
        let sid = self.session_id()?;
        // `permissions`: the session's own requests, then (for a root only) its descendants'. A subagent session
        // lists only its own (2.3.1, #64343; 2.3.0 listed none there).
        let mut ids = vec![sid.to_string()];
        if !self.session().is_some_and(|s| s.parent_id.is_some()) {
            ids.extend(self.store.family_of(sid).into_iter().filter(|id| id != sid));
        }
        ids.iter().find_map(|id| {
            self.store
                .permissions
                .get(id)
                .and_then(|l| l.first())
                .cloned()
        })
    }

    pub fn active_form(&self) -> Option<(FormInfo, Option<LocationRef>)> {
        if let Some(sid) = self.session_id() {
            for id in self
                .store
                .family_of(sid)
                .iter()
                .chain(std::iter::once(&sid.to_string()))
            {
                if let Some(f) = self.store.forms.get(id).and_then(|l| l.first()) {
                    return Some(f.clone());
                }
            }
        }
        self.store
            .forms
            .get("global")
            .and_then(|l| l.first())
            .cloned()
    }
}

/// Wheel state of the transcript: OpenTUI's `MacOSScrollAccel` (`lib/scroll-acceleration.ts`) and
/// the scroll box's fractional remainder.
#[derive(Debug, Default)]
pub struct Wheel {
    last_tick: i64,
    intervals: Vec<f64>,
    pub remainder: f64,
}

impl Wheel {
    /// Lines for a wheel tick at `now` (ms): 1 for a tick that starts a streak, more the tighter
    /// the last three intervals, at most 6. Ticks under 6 ms apart (terminals that send several
    /// per notch) count as part of the previous one.
    pub fn tick(&mut self, now: i64) -> f64 {
        const A: f64 = 0.8;
        const TAU: f64 = 3.0;
        const MAX: f64 = 6.0;
        let dt = if self.last_tick != 0 {
            Some((now - self.last_tick) as f64)
        } else {
            None
        };
        let Some(dt) = dt.filter(|dt| *dt <= 150.0) else {
            self.last_tick = now;
            self.intervals.clear();
            return 1.0;
        };
        if dt < 6.0 {
            return 1.0;
        }
        self.last_tick = now;
        self.intervals.push(dt);
        if self.intervals.len() > 3 {
            self.intervals.remove(0);
        }
        let avg = self.intervals.iter().sum::<f64>() / self.intervals.len() as f64;
        let velocity = 100.0 / avg;
        (1.0 + A * ((velocity / TAU).exp() - 1.0)).min(MAX)
    }
}
