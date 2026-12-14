//! The mini runtime (`src/mini/runtime.ts`, `runtime.lifecycle.ts`, `runtime.queue.ts`,
//! `runtime.boot.ts`, `cli/src/mini.ts`, `mini-host.ts`, `session-target.ts`): terminal setup, the
//! session target, the event stream with hydration and settling, the serial prompt queue and the
//! exit sequence, all driven from one event loop.

use super::catalog;
use super::footer::{Footer, FooterAction, FooterEvent, FooterOptions};
use super::prompt_shared::{is_compact_command, is_exit_command, is_new_command};
use super::scrollback::{Commit, Sink};
use super::splash;
use super::split::Split;
use super::subagents::{Job, JobResult};
use super::theme::{self as mtheme, RunTheme};
use super::transport::{Out, ShellWait, Transport, Wait, blocker_status, event_id_from_message};
use super::types::*;
use super::variant::{cycle_variant, format_model_label, pick_variant, resolve_variant};
use super::verbosity::{change_writes, resolve_mini_settings};
use crate::api::types::{Event, FormInfo, PermissionRequest, SessionInfo};
use crate::api::{Client, sse::SseParser};
use crate::app::TuiOptions;
use crate::keymap::{self, Keybinds};
use crossterm::event::{
    Event as CEvent, EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{IsTerminal, Read, Write};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

mod actions;
mod boot;
mod messages;
mod queue;
mod run;
mod session;
mod stream;
mod terminal;

use boot::{cursor_style, err_text, probe_palette, resolve_target, resolve_theme};
pub use run::run_mini;

const FOOTER_HEIGHT: usize = 4;
const RESIZE_DELAY: Duration = Duration::from_millis(250);
const LOCAL_REPLAY_ROW_LIMIT: usize = 100;
const SHELL_OUTPUT_GRACE: Duration = Duration::from_millis(1500);

/// Mini-only flags (`opencode-rs mini --replay/--no-replay --replay-limit`).
#[derive(Clone, Debug, Default)]
pub struct MiniOptions {
    /// `--replay` / `--no-replay`; `None` means true.
    pub replay: Option<bool>,
    /// `--replay-limit`; `None` means 200.
    pub replay_limit: Option<i64>,
}

fn fail(msg: &str) -> i32 {
    eprintln!("\x1b[91m\x1b[1mError: \x1b[0m{msg}");
    1
}

/// `mergeInput(piped, prompt)`.
pub fn merge_input(piped: Option<&str>, prompt: Option<&str>) -> Option<String> {
    let piped = piped.filter(|p| !p.is_empty());
    match (piped, prompt.filter(|p| !p.is_empty())) {
        (p, None) => p.map(str::to_string),
        (None, Some(b)) => Some(b.to_string()),
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
    }
}

// --- messages from async tasks ---------------------------------------------------------------

#[derive(Debug, Clone)]
struct Resolved {
    session: SessionInfo,
    location: String,
    model: Option<ModelSel>,
    variant: Option<String>,
    agent: Option<String>,
    resume: bool,
}

#[derive(Debug)]
struct Hydration {
    projected: Vec<Value>,
    inbox: Vec<Value>,
    permissions: Vec<PermissionRequest>,
    sources: Vec<Value>,
    forms: Vec<FormInfo>,
    globals: Option<(Vec<FormInfo>, String)>,
    active: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HydrateMode {
    Connect,
    Resize,
}

#[derive(Debug)]
enum Msg {
    Session(Result<Resolved, String>),
    SessionInfo {
        first: bool,
        history: Vec<RunPrompt>,
        model: Option<ModelSel>,
        variant: Option<String>,
    },
    NewSession(Result<Resolved, String>),
    Catalog {
        agents: Vec<RunAgent>,
        references: Vec<RunReference>,
        commands: Vec<RunCommand>,
    },
    Models(Vec<RunProvider>),
    DefaultModel(Option<ModelSel>),
    Connected(u64),
    SseEvent(u64, Box<Event>),
    Disconnected(u64),
    Hydrated(u64, HydrateMode, Box<Result<Hydration, String>>),
    Admitted(Value),
    TurnSettled {
        token: u64,
        messages: Result<Vec<Value>, String>,
    },
    TurnFailed {
        token: u64,
        error: String,
    },
    CommandSent {
        token: u64,
        error: Option<String>,
    },
    ShellSent {
        token: u64,
        error: Option<String>,
    },
    QueueAdmitted {
        error: Option<(RunPrompt, String)>,
    },
    Settled {
        messages: Result<Vec<Value>, String>,
    },
    Interrupted {
        epoch: u64,
        ok: bool,
    },
    Files {
        query: String,
        files: Vec<String>,
    },
    Job(JobResult),
    Editor(Result<Option<String>, ()>),
    SettingsSaved(Result<MiniSettings, String>),
    PermissionFailed,
    FormFailed(String),
    FormSettled {
        session_id: String,
        form_id: String,
    },
    QueuedActionFailed(String),
}

struct Sink2<'a> {
    split: &'a mut Split,
}

impl Sink for Sink2<'_> {
    fn width(&self) -> usize {
        self.split.width()
    }
    fn tail_column(&self) -> usize {
        self.split.tail_column()
    }
    fn commit(&mut self, c: Commit) {
        self.split.enqueue(c);
    }
    fn graphics(&self) -> Option<(crate::graphics::Caps, (u16, u16), usize)> {
        let (w, h) = (self.split.term_width as u16, self.split.term_height as u16);
        let mut caps = self.split.caps.clone();
        caps.resize(w, h);
        Some((caps, (w, h), self.split.split_height() as usize))
    }
}

#[derive(Clone, Debug)]
struct ActiveTurn {
    token: u64,
    prompt: RunPrompt,
    start: Instant,
    /// `admissionVersion` when the turn started.
    version: u64,
    done: bool,
    shell_deadline: Option<Instant>,
}

/// `OPENCODE_DIRECT_TRACE`: JSONL trace under `<data>/log/direct/`.
struct Trace {
    file: std::fs::File,
}

impl Trace {
    fn open(argv: &[String], cwd: &str) -> Option<Trace> {
        std::env::var_os("OPENCODE_DIRECT_TRACE")?;
        let dir = crate::util::paths::data_dir().join("log").join("direct");
        std::fs::create_dir_all(&dir).ok()?;
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let pid = std::process::id();
        let path = dir.join(format!("{stamp}-{pid}.jsonl"));
        let latest = json!({ "time": chrono::Utc::now().to_rfc3339(), "pid": pid, "cwd": cwd, "argv": argv, "path": path });
        let _ = std::fs::write(dir.join("latest.json"), format!("{latest}\n"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        let mut t = Trace { file };
        t.write(
            "trace.start",
            json!({ "argv": argv, "cwd": cwd, "path": path }),
        );
        Some(t)
    }

    fn write(&mut self, kind: &str, data: Value) {
        let line = json!({ "time": chrono::Utc::now().to_rfc3339(), "pid": std::process::id(), "type": kind, "data": data });
        let _ = writeln!(self.file, "{line}");
    }
}

pub struct Runtime {
    trace: Option<Trace>,
    client: Client,
    tx: UnboundedSender<Msg>,
    opts: TuiOptions,
    config: crate::config::Config,
    replay: bool,
    replay_limit: u32,
    directory: String,
    split: Split,
    footer: Footer,
    settings: MiniSettings,
    colors: Option<crate::theme::TerminalColors>,
    // session
    session_id: String,
    session_title: Option<String>,
    location: String,
    agent: Option<String>,
    model: Option<ModelSel>,
    default_model: Option<ModelSel>,
    variant: Option<String>,
    session_variant: Option<String>,
    providers: Vec<RunProvider>,
    variants: Vec<String>,
    shown: bool,
    history: Vec<RunPrompt>,
    local_rows: Vec<StreamCommit>,
    resolving: bool,
    // transport
    transport: Option<Transport>,
    generation: u64,
    booting: bool,
    hydrating: bool,
    buffered: Vec<Event>,
    connect_task: Option<tokio::task::JoinHandle<()>>,
    replaying: bool,
    replay_buffer: Vec<Event>,
    // queue
    queue: VecDeque<RunPrompt>,
    active: Option<ActiveTurn>,
    token: u64,
    admission_version: u64,
    admissions_inflight: usize,
    settling: bool,
    initial_input: Option<String>,
    queue_started: bool,
    // misc
    resize_at: Option<Instant>,
    title_set: bool,
    wrote_exit: bool,
    done: bool,
    kitty: bool,
    pending_editor: Option<String>,
    fatal: Option<String>,
}

impl Runtime {
    fn write_out(&mut self) {
        let bytes = self.split.take_output();
        if bytes.is_empty() {
            return;
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(&bytes);
        let _ = out.flush();
    }

    /// One frame: footer actions, height, scrollback commits, footer paint.
    fn frame(&mut self) {
        for _ in 0..16 {
            let actions = std::mem::take(&mut self.footer.actions);
            if actions.is_empty() {
                break;
            }
            for a in actions {
                self.footer_action(a);
            }
        }
        let now = Instant::now();
        self.footer.tick(now);
        let height = self.footer.height as u32;
        if height != self.split.footer_height() {
            if self.split.has_pending() {
                let (buf, cursor) = self.footer.render(now);
                self.split.footer_images.next = self.footer.placed_images();
                self.split.render(&buf, cursor);
            }
            self.split.set_footer_height(height);
        }
        let mut sink = Sink2 {
            split: &mut self.split,
        };
        self.footer.drain(&mut sink);
        let (buf, cursor) = self.footer.render(now);
        self.split.footer_images.next = self.footer.placed_images();
        self.split.render(&buf, cursor);
        self.write_out();
    }

    fn set_title(&mut self, title: Option<&str>) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let text = match title {
            Some(t) if !crate::util::locale::is_default_title(t) => {
                crate::util::locale::session_terminal_title(t)
            }
            _ => "OpenCode".into(),
        };
        let text = crate::util::locale::terminal_title_text(&text);
        let _ = write!(std::io::stdout(), "\x1b]0;{text}\x07");
        self.title_set = true;
    }

    // --- transport ---------------------------------------------------------------------------
}
