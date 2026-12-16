//! App-adjacent value types (split from `mod` for size): run options,
//! service hooks, toasts, and per-pane UI state structs. Re-exported by
//! `app` so `app::<Type>` paths are unchanged.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use serde_json::Value;

use super::App;
use super::update;
use crate::api::sse::SseMsg;

/// Options for [`crate::run`].
#[derive(Clone, Debug, Default)]
pub struct TuiOptions {
    /// Server base URL, e.g. `http://127.0.0.1:4096`.
    pub url: String,
    /// Basic-auth password (username `opencode`).
    pub password: Option<String>,
    /// Launch directory (default location).
    pub directory: String,
    /// `--session <id>`.
    pub session: Option<String>,
    /// `--continue`.
    pub continue_last: bool,
    /// `--fork` (with `--session`/`--continue`).
    pub fork: bool,
    /// `--prompt <text>`.
    pub prompt: Option<String>,
    /// `--model provider/model`.
    pub model: Option<String>,
    /// `--agent <id>`.
    pub agent: Option<String>,
    /// `--auto`: start with permissions auto-accepted.
    pub auto: bool,
    /// Storage channel segment for `<state>/<channel>/tui`.
    pub channel: String,
    /// App version shown in the home footer.
    pub version: String,
    /// Terminal environment variables forwarded to new sessions.
    pub environment: HashMap<String, String>,
    /// Managed background service controls (`server.service`); `None` for `--server` and
    /// `--standalone`.
    pub service: Option<ServiceHooks>,
    /// The CLI's update checks (`TuiInput.updater`); `None` hides `/update` and the update notice.
    pub updater: Option<update::UpdaterHooks>,
    /// `server.local`: the server runs on this machine, so it can read file paths from this terminal
    /// (pasted attachments send their source path). False for `--server`.
    pub local_server: bool,
}

/// An async endpoint resolution (`Service.ensure` behind a managed-service control).
pub type EndpointHook = std::sync::Arc<
    dyn Fn() -> futures::future::BoxFuture<'static, anyhow::Result<crate::api::Endpoint>>
        + Send
        + Sync,
>;

/// `TuiInput.server.service`: how the TUI recovers its managed background service.
#[derive(Clone)]
pub struct ServiceHooks {
    /// `service.reconnect()`: find the running service, starting it again if it stopped
    /// (possibly on a new port/password).
    pub reconnect: EndpointHook,
    /// `service.restart()`: stop the service (handing persistent terminals off) and start it again.
    pub restart: EndpointHook,
}

impl std::fmt::Debug for ServiceHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceHooks")
    }
}

pub type Apply = Box<dyn FnOnce(&mut App) + Send>;

pub enum AppMsg {
    Sse(SseMsg),
    Apply(Apply),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Home,
    Session(String),
    /// Plugin route (`diff`, `stats`).
    Plugin(String),
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub title: Option<String>,
    pub message: String,
    pub variant: String,
    pub duration: u64,
    pub action: Option<(String, String)>,
    pub shown: Option<Instant>,
}

impl Toast {
    pub fn new(variant: &str, message: impl Into<String>) -> Toast {
        Toast {
            title: None,
            message: message.into(),
            variant: variant.into(),
            duration: 5000,
            action: None,
            shown: None,
        }
    }
    pub fn title(mut self, t: impl Into<String>) -> Toast {
        self.title = Some(t.into());
        self
    }
    pub fn duration(mut self, d: u64) -> Toast {
        self.duration = d;
        self
    }
}

/// Per-session view state.
#[derive(Clone, Debug, Default)]
pub struct SessionView {
    /// Lines scrolled up from the bottom (0 = following).
    pub scroll_from_bottom: usize,
    pub expanded: HashMap<String, bool>,
    pub sidebar_open: Option<bool>,
    /// Floated by a click on the footer's indicator: an overlay at any width,
    /// unrecorded in layout (upstream `float()`).
    pub sidebar_float: bool,
    /// When the floating sidebar started sliding in (slide-in animation).
    pub sidebar_float_since: Option<std::time::Instant>,
    /// A slide-out in flight: (openness when it started, start instant).
    pub sidebar_float_closing: Option<(f64, std::time::Instant)>,
    pub loaded: bool,
    /// Invisible lines appended so a jump target can reach the viewport top.
    pub nav_slack: usize,
}

/// Autocomplete popup state.
#[derive(Clone, Debug, Default)]
pub struct Autocomplete {
    pub mode: String,
    pub index: usize,
    pub selected: usize,
    pub items: Vec<AcItem>,
    pub loading: bool,
    pub error: bool,
    pub query: String,
    pub armed: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct AcItem {
    pub display: String,
    pub description: Option<String>,
    pub label: Option<String>,
    pub value: String,
    pub kind: String,
    pub directory: bool,
    pub data: Value,
    /// A file option's path without its line range (`part.path`, what frecency records).
    pub path: Option<String>,
    pub destructive: Option<String>,
}

/// What OpenTUI sends when the renderer stops: the terminal's default cursor color and style.
pub const CURSOR_RESET: &str = "\x1b]12;default\x07\x1b]112\x07\x1b[0 q";

/// The cursor color (OSC 12) and style (DECSCUSR) the terminal was last given. Like OpenTUI's renderer, each is
/// sent only when it changes, while a text input shows the cursor; nothing is sent while none does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CursorSent {
    pub style: Option<u8>,
    pub color: Option<crate::theme::Rgba>,
}

impl CursorSent {
    /// The escape sequences that bring the terminal to `look`.
    pub fn update(&mut self, look: Option<(u8, crate::theme::Rgba)>) -> String {
        let Some((style, color)) = look else {
            return String::new();
        };
        let mut out = String::new();
        if self.color != Some(color) {
            out.push_str(&format!(
                "\x1b]12;#{:02x}{:02x}{:02x}\x07",
                color.r, color.g, color.b
            ));
            self.color = Some(color);
        }
        if self.style != Some(style) {
            out.push_str(&format!("\x1b[{style} q"));
            self.style = Some(style);
        }
        out
    }
}

/// Permission prompt UI state.
#[derive(Clone, Debug, Default)]
pub struct PermissionUi {
    pub id: String,
    pub selected: usize,
    pub expanded: bool,
    pub rejecting: bool,
    pub reject_text: String,
}

/// Form prompt UI state.
#[derive(Clone, Debug, Default)]
pub struct FormUi {
    pub id: String,
    pub tab: usize,
    pub row: usize,
    pub answers: serde_json::Map<String, Value>,
    pub editing: bool,
    pub text: String,
    pub error: Option<String>,
    pub acknowledged: HashSet<String>,
    pub review_scroll: usize,
}
