//! Automations (`core/src/automation.ts`, `automation/sql.ts`, `schema/src/automation.ts`), opencode 2.3.1's
//! replacement for scheduled prompts. 2.4.1 turns them on by default; the top-level `automations: false` turns them off
//! for a directory (`experimental.automations` and its old name `schedules` before).
//!
//! An automation belongs to a project. On a timer (`at` once, `every` interval or `cron`, each in a zone) it either
//! sends a prompt (`{type: "prompt"}`) to an existing session or to a new child of its creating session with a
//! subagent on every run, or runs a Code Mode program with no model (`{type: "code"}`, see [`code`]) that keeps JSON
//! state between runs and can hand off one prompt. `expires` stops it for good. Rows live in the `automation` table;
//! [`Automations::run`] runs due rows. Every server process runs the loop, and a lease on KV `automation:leader`
//! (TTL 60 s, heartbeat 20 s while ticking, released when nothing is active) elects one leader per database, so an
//! automation runs once across processes sharing a data directory.
//!
//! An `event` trigger watches a connected MCP server's push event instead: the
//! leader opens one stream per active watch ([`event`]), runs the action on each event with the event as input, and
//! keeps its place in `event_position` (`{agent, cursor}`), so a restart, or another process taking the lease,
//! resumes from the last committed event. Watches a 2.3.1 process created in the same database run here too.

pub mod code;
pub mod event;
pub mod shell;
pub mod time;
pub mod tools;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value};

use oc_schema::types::SessionInfo;
use oc_storage::Database;

use crate::permission::{PermissionError, Source};

pub use time::Zone;

mod engine;
mod manage;
mod record;
mod run;
mod scheduler;
mod timing;
mod watches;

pub use manage::UpdateInput;
use record::COLUMNS;
pub use record::{CreateInput, Row, encode_action, encode_trigger};
pub use timing::{following, next_cron, parse_time};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const MIN_PROMPT_INTERVAL: f64 = MINUTE as f64;
const MIN_CODE_INTERVAL: f64 = 15_000.0;
/// A run this far past its due time is marked late.
const LATE_AFTER: i64 = MINUTE;
/// The loop re-reads the table at least this often, so clock jumps and missed doorbells are caught.
pub const MAX_SLEEP: i64 = 30_000;
pub const LEADER_KEY: &str = "automation:leader";
pub const LEADER_TTL: i64 = 2 * MAX_SLEEP;
/// How long a due automation waits before its location's flag is read again, while automations are off there.
const DISABLED_RETRY: i64 = HOUR;
/// How long an automation whose prompt failed waits before trying again.
const FAILED_RETRY: i64 = 5 * MINUTE;
const TICK_CONCURRENCY: usize = 4;

/// `Automation.DisabledError`'s message.
pub const DISABLED: &str =
    "Automations are disabled. Set automations to true in config to enable them.";

/// What an unset top-level `automations` means: 2.4.1 (#65296) reads `Config.latest(entries, "automations") ?? true`, so
/// automations are on unless a config turns them off.
pub const DEFAULT_ENABLED: bool = true;

/// The `/automation` command template (`plugin/command/automation.txt`).
pub const COMMAND_TEMPLATE: &str = include_str!("../../../../assets/prompt/command/automation.txt");
pub const COMMAND: &str = "automation";
pub const COMMAND_DESCRIPTION: &str =
    "create an automation, or list, update, pause, resume and delete this project's automations";
pub const PLUGIN_ID: &str = "opencode.tool.automation";

/// `Automation.runSessionID`: the child session a `{subagent}` run starts, derived from the run so a retry adopts it.
pub fn run_session_id(id: &str, run: i64) -> String {
    format!("ses_{id}_{run}")
}

/// `Automation.isRunSession`: a `{subagent}` run's child, which finishes without reporting to or waking its parent.
pub fn is_run_session(session_id: &str) -> bool {
    session_id.starts_with("ses_aut_")
}

/// The failures of the automation service.
#[derive(Debug, Clone, PartialEq)]
pub enum AutomationError {
    /// `Automation.NotFoundError`
    NotFound(String),
    /// `Automation.InvalidError`
    Invalid(String),
    /// `Automation.DisabledError`
    Disabled,
    /// `Session.NotFoundError`
    SessionNotFound(String),
    /// `Permission.BlockedError` (its message)
    Blocked(String),
    /// `Permission.CorrectedError` (the feedback)
    Corrected(String),
    /// A declined permission: a defect upstream (it ends the tool call, or the HTTP request with a 500).
    Declined,
    /// `FileSystem.DirectoryNotFoundError`: a location whose folder is gone.
    DirectoryNotFound(String),
    /// Anything else a run can fail with (a failed admission, a storage error).
    Other(String),
}

impl AutomationError {
    pub fn message(&self) -> String {
        match self {
            AutomationError::NotFound(id) => format!("Automation not found: {id}"),
            AutomationError::Invalid(reason) => reason.clone(),
            AutomationError::Disabled => DISABLED.to_string(),
            AutomationError::SessionNotFound(id) => format!("Session not found: {id}"),
            AutomationError::Blocked(message) => message.clone(),
            AutomationError::Corrected(feedback) => feedback.clone(),
            AutomationError::Declined => "The user declined this tool call".to_string(),
            AutomationError::DirectoryNotFound(directory) => {
                format!("Directory not found: {directory}")
            }
            AutomationError::Other(message) => message.clone(),
        }
    }

    pub(crate) fn from_permission(error: PermissionError) -> AutomationError {
        match error {
            blocked @ PermissionError::Blocked { .. } => {
                AutomationError::Blocked(blocked.to_string())
            }
            PermissionError::Corrected { feedback } => AutomationError::Corrected(feedback),
            PermissionError::Declined => AutomationError::Declined,
        }
    }
}

impl std::fmt::Display for AutomationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

/// Why one opening of an event watch ended.
#[derive(Debug)]
enum WatchError {
    /// `Automation.EventDisconnected`: the stream broke or the server is not connected; it may reopen.
    Disconnected(String),
    Failed(AutomationError),
}

impl From<AutomationError> for WatchError {
    fn from(error: AutomationError) -> WatchError {
        WatchError::Failed(error)
    }
}

impl From<event::Failure> for WatchError {
    fn from(failure: event::Failure) -> WatchError {
        match failure {
            event::Failure::Disconnected(message) => WatchError::Disconnected(message),
            event::Failure::Error(message) => WatchError::Failed(AutomationError::Other(message)),
        }
    }
}

/// `Permission.invocation(context)`: the tool call that creates an automation. A tool call belongs to the model
/// request that issued it, even if the session has since switched agents.
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub session_id: String,
    pub agent: String,
    pub source: Source,
}

impl Invocation {
    pub fn of(ctx: &oc_tools::ToolContext) -> Invocation {
        Invocation {
            session_id: ctx.session_id.clone(),
            agent: ctx.agent.clone(),
            source: Source {
                kind: "tool".into(),
                message_id: ctx.message_id.clone(),
                id: ctx.call_id.clone(),
            },
        }
    }
}

/// `matchesAuthor(owner, agent, invocation)`
pub(crate) fn matches_author(
    owner: &SessionInfo,
    agent: Option<&str>,
    invocation: &Invocation,
) -> bool {
    invocation.session_id == owner.id && Some(invocation.agent.as_str()) == agent
}

/// The location settings an automation follows (`settings(directory)`): config is per location, so an automation
/// follows the config of the directory it runs in.
#[derive(Debug, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub timezone: Option<String>,
}

/// No config: automations on ([`DEFAULT_ENABLED`]).
impl Default for Settings {
    fn default() -> Self {
        settings_of(&[])
    }
}

/// What the automation service needs from the server: admitting a prompt through the session API
/// (`sessions.prompt`, which also wakes the session).
pub trait Prompter: Send + Sync {
    fn prompt(
        &self,
        session_id: String,
        id: String,
        text: String,
        metadata: Map<String, Value>,
    ) -> BoxFuture<'static, Result<(), AutomationError>>;
    /// `execution.wake(sessionID)`
    fn wake(&self, session_id: &str);
    /// Boots the location of `directory` the way the server does on first use (reading its config boots it), before
    /// the service reads that config.
    fn boot(&self, _directory: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

/// The loop's clock (`Clock.currentTimeMillis`). Tests install a manual clock that follows tokio's paused time.
pub enum Clock {
    System,
    /// `base + (tokio now − start) + offset`: follows tokio's (paused) time.
    Manual {
        base: i64,
        start: tokio::time::Instant,
        offset: AtomicI64,
    },
    /// Stands still until set or advanced (`TestClock`).
    Fixed(AtomicI64),
}

impl Clock {
    pub fn manual(base: i64) -> Clock {
        Clock::Manual {
            base,
            start: tokio::time::Instant::now(),
            offset: AtomicI64::new(0),
        }
    }

    pub fn fixed(at: i64) -> Clock {
        Clock::Fixed(AtomicI64::new(at))
    }

    pub fn now(&self) -> i64 {
        match self {
            Clock::System => oc_schema::id::now_ms() as i64,
            Clock::Manual {
                base,
                start,
                offset,
            } => base + start.elapsed().as_millis() as i64 + offset.load(Ordering::SeqCst),
            Clock::Fixed(at) => at.load(Ordering::SeqCst),
        }
    }

    /// `TestClock.setTime`
    pub fn set(&self, ms: i64) {
        let delta = ms - self.now();
        self.advance(delta);
    }

    /// `TestClock.adjust` without sleeping.
    pub fn advance(&self, ms: i64) {
        match self {
            Clock::Manual { offset, .. } | Clock::Fixed(offset) => {
                offset.fetch_add(ms, Ordering::SeqCst);
            }
            Clock::System => {}
        }
    }
}

/// `Latch`: `open` releases every waiter and stays open until `close`.
#[derive(Default)]
struct Doorbell {
    open: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Doorbell {
    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    fn close(&self) {
        self.open.store(false, Ordering::SeqCst);
    }
    /// `doorbell.await.pipe(Effect.timeoutOption(ms))`
    async fn wait(&self, ms: i64) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.open.load(Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(ms.max(0) as u64), notified).await;
    }
}

#[derive(Default)]
struct Lease {
    leading: bool,
    /// `leadership !== "unchecked"`: claim once on startup even with nothing active, since a finished automation
    /// may have left a prompt pending.
    checked: bool,
}

/// `ListInput`
#[derive(Debug, Clone, Default)]
pub struct ListInput {
    pub session_id: Option<String>,
    pub project_id: Option<String>,
    /// Only automations in the project that owns this absolute directory, or that ran in it.
    pub directory: Option<String>,
}

/// The automation service (`Automation.Service`).
pub struct Automations {
    db: Database,
    app: Weak<crate::app::App>,
    engine: OnceLock<Weak<crate::runner::Engine>>,
    prompter: OnceLock<Arc<dyn Prompter>>,
    doorbell: Doorbell,
    owner: String,
    lease: Mutex<Lease>,
    clock: Clock,
    /// The running event watches, by automation (`watches`, a FiberMap).
    watches: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// This service, for the shell commands a run leaves running (forked in the service's scope).
    this: Weak<Automations>,
    /// Runs in progress in this process, counted (`inflight` upstream): a shell run
    /// counts from launch until its forked completion watcher settles it.
    inflight: Arc<Mutex<HashMap<String, usize>>>,
}

type Values<'a> = Vec<(&'a str, Sql)>;

fn text(v: &str) -> Sql {
    Sql::Text(v.to_string())
}

fn opt(v: Option<i64>) -> Sql {
    v.map(Sql::Integer).unwrap_or(Sql::Null)
}

fn json_sql(v: &Value) -> Sql {
    if v.is_null() {
        Sql::Null
    } else {
        Sql::Text(v.to_string())
    }
}

/// Node's `path.isAbsolute` for the platform.
pub fn is_absolute(input: &str) -> bool {
    std::path::Path::new(input).is_absolute()
        || (cfg!(windows) && (input.starts_with('/') || input.starts_with('\\')))
}

/// The location settings from its config entries: the top-level `automations` setting (see [`DEFAULT_ENABLED`]) and
/// `timezone`.
pub fn settings_of(entries: &[oc_config::Entry]) -> Settings {
    Settings {
        enabled: oc_config::fold::latest(entries, |i| i.automations.as_ref())
            .copied()
            .unwrap_or(DEFAULT_ENABLED),
        timezone: oc_config::fold::latest(entries, |i| i.timezone.as_ref()).cloned(),
    }
}

#[cfg(test)]
mod tests;
