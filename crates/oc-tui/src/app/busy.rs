//! Busy status line (an opencode-rs addition; upstream only shows the KnightRider bar in the prompt footer).
//!
//! From the moment Enter is pressed until the session goes idle, a line near the prompt shows a
//! spinner, what the session is doing right now, the elapsed time, the output token count and the
//! interrupt hint:
//!
//! ```text
//! ⠹ Waiting for Claude Sonnet 4.5… (12s · esc to interrupt)
//! ⠼ Running shell… (1m 05s · ↓ 1.2k tokens · esc to interrupt)
//!   $ npm test
//! ```
//!
//! A shell command goes on its own row under the status. The transcript's own live "Thinking" row
//! is not drawn while this line is shown (see `ui::transcript`), so thinking appears once, here.
//!
//! The phase is derived only from what the TUI already has: the optimistic submission (outbox), the
//! inbox, the projected messages (`session.step.*`, `session.text.*`, `session.reasoning.*`,
//! `session.tool.*`, `session.retry.scheduled`, `session.compaction.*`, `session.shell.*`), pending
//! permissions/forms and the MCP catalog. No endpoint or event type is added.

use super::App;
use crate::api::types::*;
use crate::store::Store;
use crate::theme::{Rgba, Theme};
use crate::ui::text::*;

mod activity;
mod render;

pub use activity::{active, current, derive, tokens, tool_label};
pub use render::{LineOpts, format_elapsed, format_tokens, line, lines};

/// Drop a turn whose submission was acknowledged but whose execution never started after this long.
pub const STALE_MS: i64 = 10_000;

/// One busy period of a session, from Enter (or the first sign of a run) until the session is idle.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    /// Epoch ms when Enter was pressed (or when the run was first observed).
    pub started: i64,
    /// Epoch ms when the server acknowledged the submission; `None` while the request is in flight.
    pub acked: Option<i64>,
}

/// What the session is doing.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// The prompt request is in flight.
    Sending,
    /// The server accepted the prompt but has not taken it into a step yet (location load, plugin
    /// activation, MCP connection, instructions).
    SettingUp,
    /// Like `SettingUp`, while MCP servers of the location are still connecting.
    ConnectingMcp,
    /// The request to the model is being prepared or is out; no output yet (model name).
    Waiting(String),
    /// Reasoning is streaming (the title of the latest thought, like the transcript's `Thinking: <title>`).
    Thinking(Option<String>),
    Writing,
    /// A tool call's input is streaming (tool display name).
    Preparing(String),
    /// A tool is executing (label, number of other running tools).
    Running(String, usize),
    /// A shell command is running (first line of the command, number of other running tools).
    Shell(Option<String>, usize),
    /// A provider retry is scheduled.
    Retrying {
        at: i64,
        attempt: i64,
    },
    Compacting,
    Permission,
    Question,
}

impl Phase {
    /// The status phrase, ending with an ellipsis.
    pub fn phrase(&self, now: i64) -> String {
        match self {
            Phase::Sending => "Sending…".into(),
            Phase::SettingUp => "Setting up…".into(),
            Phase::ConnectingMcp => "Connecting to MCP servers…".into(),
            Phase::Waiting(model) if model.is_empty() => "Waiting for the model…".into(),
            Phase::Waiting(model) => format!("Waiting for {model}…"),
            Phase::Thinking(None) => "Thinking…".into(),
            Phase::Thinking(Some(title)) => format!("Thinking: {title}…"),
            Phase::Writing => "Writing…".into(),
            Phase::Preparing(tool) => format!("Preparing {tool}…"),
            Phase::Running(label, 0) => format!("{label}…"),
            Phase::Running(label, more) => format!("{label}… (+{more} more)"),
            Phase::Shell(_, 0) => "Running shell…".into(),
            Phase::Shell(_, more) => format!("Running shell… (+{more} more)"),
            Phase::Retrying { at, attempt } => {
                // Same countdown as the transcript's retry row, which refreshes once per wall-clock second.
                let now = now - now.rem_euclid(1000);
                let secs = ((at - now).max(0) + 999) / 1000;
                if secs > 0 {
                    format!("Retrying in {secs}s (attempt {attempt})…")
                } else {
                    format!("Retrying (attempt {attempt})…")
                }
            }
            Phase::Compacting => "Compacting…".into(),
            Phase::Permission => "Waiting for permission…".into(),
            Phase::Question => "Waiting for your answer…".into(),
        }
    }

    /// The row under the status (the shell command), if any.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Phase::Shell(Some(cmd), _) => Some(cmd),
            _ => None,
        }
    }

    /// Phases that need the user's attention or report trouble use the warning color.
    pub fn warning(&self) -> bool {
        matches!(
            self,
            Phase::Retrying { .. } | Phase::Permission | Phase::Question
        )
    }
}

/// Everything the derivation looks at.
pub struct Inputs<'a> {
    pub store: &'a Store,
    pub sid: &'a str,
    pub turn: Option<&'a Turn>,
    pub models: &'a [ModelInfo],
    /// Model the next request will use (session model or the prompt's selection).
    pub fallback_model: Option<&'a ModelRef>,
    /// Location directory, for relative paths in tool labels.
    pub cwd: Option<&'a str>,
    /// Some MCP server of the location is still connecting.
    pub mcp_connecting: bool,
    /// A permission prompt / form is waiting for the user.
    pub permission: bool,
    pub question: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub phase: Phase,
    /// Epoch ms the timer counts from (`None`: no known start).
    pub started: Option<i64>,
    /// Output (+ reasoning) tokens of the current run, and whether part of it is estimated.
    pub tokens: Option<(f64, bool)>,
}

impl App {
    /// The busy status of the current session, if it is busy.
    pub fn busy_status(&self) -> Option<Status> {
        let sid = self.session_id()?;
        let turn = self.busy.get(sid);
        if !active(&self.store, sid, turn) {
            return None;
        }
        let models = self.models_ref();
        let fallback = self
            .session()
            .and_then(|s| s.model.clone())
            .or_else(|| self.current_model());
        let cwd = self.location_dir();
        let mcp_connecting = self
            .loc()
            .and_then(|l| l.mcp.as_ref())
            .is_some_and(|l| l.iter().any(|s| s.status.status == "pending"));
        derive(&Inputs {
            store: &self.store,
            sid,
            turn,
            models,
            fallback_model: fallback.as_ref(),
            cwd: Some(&cwd),
            mcp_connecting,
            permission: self.active_permission().is_some(),
            question: self.active_form().is_some(),
        })
    }

    /// The rendered status rows for the current session (empty when idle).
    pub(super) fn busy_lines(&self, t: &Theme, width: usize, color: Rgba) -> Vec<SLine> {
        let Some(st) = self.busy_status() else {
            return vec![];
        };
        let Some(sid) = self.session_id() else {
            return vec![];
        };
        let animations = self.config.animations();
        let spinner = if animations {
            self.spinner_frame()
        } else {
            "⋯"
        };
        // The hint only applies where the interrupt key works: prompt focused, not in shell mode.
        let key = if self.active_permission().is_none()
            && self.active_form().is_none()
            && !self.editor.shell
            && self.store.is_running(sid)
        {
            // Shown like upstream's footer hint ("esc", not the keymap's "escape").
            self.keybinds
                .shortcut("session.interrupt")
                .replace("escape", "esc")
        } else {
            String::new()
        };
        lines(
            &st,
            &LineOpts {
                theme: t,
                spinner,
                spinner_color: color,
                interrupt_key: &key,
                armed: self.interrupt > 0,
                now: self.now(),
                width,
            },
        )
    }

    /// Start (or keep) the busy turn of a session when a prompt or shell command is submitted.
    pub fn turn_begin(&mut self, sid: &str) {
        let now = self.now();
        let running = self.store.is_running(sid);
        let fresh = self
            .busy
            .get(sid)
            .is_none_or(|t| !running && t.acked.is_some());
        if fresh {
            self.busy.insert(
                sid.to_string(),
                Turn {
                    started: now,
                    acked: None,
                },
            );
        }
    }

    /// The submission request finished: `ok` acknowledges it, an error ends the turn unless a run
    /// is going on anyway. `oneshot` ends it right away when nothing is running (`!` shell commands
    /// complete within their request).
    pub fn turn_acked(&mut self, sid: &str, ok: bool, oneshot: bool) {
        let running = self.store.is_running(sid);
        if !running && (!ok || oneshot) {
            self.busy.remove(sid);
            return;
        }
        let now = self.now();
        if let Some(t) = self.busy.get_mut(sid) {
            t.acked.get_or_insert(now);
        }
    }

    /// Track execution lifecycle events.
    pub fn turn_event(&mut self, ev: &Event) {
        let Some(sid) = ev.session_id().map(str::to_string) else {
            return;
        };
        match ev.kind.as_str() {
            "session.execution.started" => {
                let now = self.now();
                let t = self.busy.entry(sid).or_insert(Turn {
                    started: now,
                    acked: Some(now),
                });
                t.acked.get_or_insert(now);
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                self.busy.remove(&sid);
            }
            _ => {}
        }
    }

    /// Periodic upkeep: adopt runs observed without a turn (resumed or remotely started sessions)
    /// and drop turns whose execution never started.
    pub fn turn_tick(&mut self) {
        let now = self.now();
        let before = self.busy.len();
        let store = &self.store;
        self.busy
            .retain(|sid, t| store.is_running(sid) || t.acked.is_none_or(|a| now - a < STALE_MS));
        if self.busy.len() != before {
            self.dirty = true;
        }
        if let Some(sid) = self.session_id().map(str::to_string)
            && self.store.is_running(&sid)
            && !self.busy.contains_key(&sid)
        {
            let started = current(&self.store, &sid)
                .first()
                .map(|m| m.time.created)
                .filter(|c| *c > 0)
                .unwrap_or(now)
                .min(now);
            self.busy.insert(
                sid,
                Turn {
                    started,
                    acked: Some(now),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests;
