//! OpenCode Console event watches (`packages/core/src/plugin/provider/opencode-watches.ts`, 2.2.7, the
//! `console_watches` flag): while a location's Console config advertises watches (`x-opencode-event-watches`) and the
//! flag is on, the location offers the `console_watch` tools (`watch`, `unwatch`, `watches`, `events`, through Code
//! Mode), shares one event connection per Console workspace that wakes watching sessions, watches the pull request
//! `gh pr create` opened and the branch `git push` updated (telling the session once when Console refuses), forgets a
//! deleted session's watches and starts the wake count over at each prompt.
//!
//! The connection is a WebSocket (`/api/event-watches/stream`) that Console ends every 9.5 minutes with close code
//! 4401 (the client reconnects at once); when the upgrade fails the client long polls `/api/event-watches/events`
//! with Console's cursor for 10 minutes, then tries the WebSocket again. Other failures back off from 1 second up to
//! a minute. Every location the server loads joins the connection of its workspace; the first one delivers.
//!
//! Wakes are synthetic steers (`msg_watch_<sha256 of the event IDs>`). Five wakes in 10 minutes, or 20 since the
//! person's last prompt, and further updates wait for a person: they are admitted without resuming the session. CI
//! updates (`workflow_run`, `workflow_job`) count toward the 20 but not the window; the member's own words start the
//! count over.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use oc_tools::tool::{DefinitionContext, ErrorCause, Namespace, ToolOptions};
use oc_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use sha2::Digest;

mod api;
mod describe;
mod host;
mod stream;
mod tools;

use api::{
    Failure, call, cancel_session, create, expect_ok, forget, invalid, js_number, list, request,
};
pub use describe::{fence, shell_target};
use describe::{js_regex, label, sha256, title, wake_text};
pub use host::AppHost;
pub use stream::WatchEvent;
use stream::run;
pub use tools::{is_watch_tool, tools};

/// The `GET /api/v2/config` response header Console sends while the workspace has event watches.
pub const HEADER: &str = "x-opencode-event-watches";
/// The close code Console ends each socket's lease with, after 9.5 minutes or at the sign-in's expiry if sooner. The
/// client reconnects at once, without backoff, through the same authenticated upgrade.
pub const LEASE_CLOSE_CODE: u16 = 4401;
/// The close code for a client message Console found too long; the client logs it and reconnects with backoff.
pub const OVERSIZED_CLOSE_CODE: u16 = 1009;
/// A socket silent for longer than Console's longest lease has died unnoticed, such as across a laptop's sleep.
const SILENCE: Duration = Duration::from_secs(11 * 60);
/// The most event IDs Console takes in one acknowledgement, each at most 128 characters.
pub const ACK_LIMIT: usize = 1000;
/// How long a poll waits for events, in seconds; Console's maximum.
const POLL_WAIT: u64 = 25;
/// How long the client polls before it tries the WebSocket again.
const POLL_RETRY_WEBSOCKET: Duration = Duration::from_secs(10 * 60);
/// How long the WebSocket may take to open (the socket's `openTimeout`).
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Wakes in 10 minutes, and since the user's last prompt, before updates wait for a person, so agents can't loop.
pub const WINDOW_LIMIT: usize = 5;
pub const PROMPT_LIMIT: f64 = 20.0;
const WINDOW_MS: i64 = 10 * 60 * 1000;
const DELETED_RETENTION_MS: i64 = 72 * 60 * 60 * 1000;
/// The tools' namespace.
pub const NAMESPACE: &str = "console_watch";
/// The most of an event type's description `events` shows.
const MAX_DESCRIPTION: usize = 300;

const NAMESPACE_DESCRIPTION: &str = "Watch Slack threads, GitHub pull requests, issues, commits and Actions runs, and the workspace's MCP servers' events through OpenCode Console. The session wakes on its own when they change. A pull request it opened wakes it when a check fails and once when all have finished, so don't wait on CI with `gh pr checks --watch`, `gh run watch` or `sleep`.";

// ---- the Console and the host -------------------------------------------------------------------

/// Resolves the sign-in's request headers on every use, so a refreshed token is the one sent.
pub type HeadersFn =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<(String, String)>, String>> + Send + Sync>;

/// One Console workspace's sign-in, as the plugin resolved it. `key` names the workspace.
#[derive(Clone)]
pub struct Console {
    pub key: String,
    pub server: String,
    pub headers: HeadersFn,
}

/// A wake or notice for a session (`ctx.session.synthetic`).
#[derive(Debug, Clone, PartialEq)]
pub struct Synthetic {
    pub session_id: String,
    pub id: String,
    pub text: String,
    pub description: Option<String>,
    pub metadata: Map<String, Value>,
    /// `resume`: `None` and `Some(true)` wake the session.
    pub resume: Option<bool>,
}

/// Why a synthetic input was not admitted.
#[derive(Debug, Clone, PartialEq)]
pub enum SyntheticError {
    /// `Session.SyntheticConflictError`: the ID names another durable record.
    Conflict,
    Other(String),
}

/// What the watches need from the server: its sessions, the plugin's storage, the clock and its user agent.
#[async_trait]
pub trait Host: Send + Sync {
    /// `ctx.session.get`: `Ok(false)` for `Session.NotFoundError`.
    async fn session_exists(&self, session_id: &str) -> Result<bool, String>;
    /// `ctx.session.synthetic` (steer delivery), which wakes the session unless `resume` is false.
    async fn synthetic(&self, input: Synthetic) -> Result<(), SyntheticError>;
    fn storage_get(&self, key: &str) -> Option<Value>;
    fn storage_set(&self, key: &str, value: Value);
    fn storage_remove(&self, key: &str);
    /// The first `limit` entries whose key starts with `prefix`, in key order.
    fn storage_scan(&self, prefix: &str, limit: usize) -> Vec<(String, Value)>;
    /// `Clock.currentTimeMillis`.
    fn now(&self) -> i64;
    /// The IDs of deleted sessions (`session.deleted`), from now on.
    fn session_deleted(&self) -> BoxStream<'static, String>;
    /// Sent with every Console request.
    fn user_agent(&self) -> String;
}

// ---- shared connections -------------------------------------------------------------------------

/// One location's watching: its sign-in (replaced in place when the same workspace's sign-in changes).
pub struct Member {
    id: u64,
    console: Mutex<Console>,
    host: Arc<dyn Host>,
    http: reqwest::Client,
    /// Work forked in the location's scope (the deletion subscription, auto-watches), stopped when it stops.
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
}

impl Member {
    fn console(&self) -> Console {
        self.console.lock().clone()
    }

    fn fork(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        let handle = tokio::spawn(future).abort_handle();
        let mut tasks = self.tasks.lock();
        tasks.retain(|t| !t.is_finished());
        tasks.push(handle);
    }
}

struct Hub {
    members: Vec<Arc<Member>>,
    task: Option<tokio::task::AbortHandle>,
}

/// Every location the server loads shares one connection per Console workspace.
static HUBS: Lazy<Mutex<HashMap<String, Hub>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// The watching member of each location (by location key).
static LOCATIONS: Lazy<Mutex<HashMap<String, Arc<Member>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

static NEXT_MEMBER: AtomicU64 = AtomicU64::new(1);

/// The first backoff of a workspace's connection, when a test set another than a second.
static BACKOFF: Lazy<Mutex<HashMap<String, Duration>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Sets the first backoff of workspace `key`'s connection (tests, which can't move the clock under it).
#[doc(hidden)]
pub fn set_backoff(key: &str, first: Duration) {
    BACKOFF.lock().insert(key.to_string(), first);
}

fn leader(key: &str) -> Option<Arc<Member>> {
    HUBS.lock()
        .get(key)
        .and_then(|hub| hub.members.first().cloned())
}

fn is_leader(member: &Member) -> bool {
    leader(&member.console().key).is_some_and(|l| l.id == member.id)
}

fn join(member: &Arc<Member>) {
    let key = member.console().key;
    let mut hubs = HUBS.lock();
    if let Some(hub) = hubs.get_mut(&key) {
        hub.members.push(member.clone());
        return;
    }
    hubs.insert(
        key.clone(),
        Hub {
            members: vec![member.clone()],
            task: None,
        },
    );
    // Detached so the connection outlives the location that opened it while other locations still use it.
    let task = tokio::spawn(run(key.clone())).abort_handle();
    if let Some(hub) = hubs.get_mut(&key) {
        hub.task = Some(task);
    }
}

fn leave(member: &Member) {
    for task in member.tasks.lock().drain(..) {
        task.abort();
    }
    let mut hubs = HUBS.lock();
    let key = member.console().key;
    let Some(hub) = hubs.get_mut(&key) else {
        return;
    };
    hub.members.retain(|m| m.id != member.id);
    if !hub.members.is_empty() {
        return;
    }
    if let Some(hub) = hubs.remove(&key)
        && let Some(task) = hub.task
    {
        task.abort();
    }
}

/// `sync`: starts watching at location `location` for `next`, or stops when it is `None`; a new workspace replaces
/// the old one. True when the location's tools changed (the tool registry reloads).
pub fn sync(location: &str, next: Option<Console>, host: Arc<dyn Host>) -> bool {
    let current = LOCATIONS.lock().get(location).cloned();
    if let (Some(current), Some(next)) = (&current, &next)
        && current.console().key == next.key
    {
        *current.console.lock() = next.clone();
        return false;
    }
    if current.is_none() && next.is_none() {
        return false;
    }
    if let Some(current) = current {
        LOCATIONS.lock().remove(location);
        leave(&current);
    }
    if let Some(next) = next {
        let member = Arc::new(Member {
            id: NEXT_MEMBER.fetch_add(1, Ordering::Relaxed),
            console: Mutex::new(next),
            http: oc_util::http::client(),
            host,
            tasks: Mutex::new(Vec::new()),
        });
        join(&member);
        // Every location hears every deletion; the connection's first member alone cleans up.
        let deleted = member.host.session_deleted();
        let weak = Arc::downgrade(&member);
        member.fork(async move {
            use futures::StreamExt;
            let mut deleted = deleted;
            while let Some(session_id) = deleted.next().await {
                let Some(member) = weak.upgrade() else { return };
                if !is_leader(&member) {
                    continue;
                }
                if let Err(cause) = forget(&member, &session_id).await {
                    tracing::warn!(session_id = %session_id, cause = %cause, "failed to cancel a deleted session's watches");
                }
            }
        });
        LOCATIONS.lock().insert(location.to_string(), member);
    }
    true
}

/// Whether location `location` watches.
pub fn active(location: &str) -> bool {
    LOCATIONS.lock().contains_key(location)
}

fn member(location: &str) -> Option<Arc<Member>> {
    LOCATIONS.lock().get(location).cloned()
}

fn streak_key(session_id: &str) -> String {
    format!("watch-streak:{session_id}")
}

fn deleted_key(session_id: &str) -> String {
    format!("watch-deleted:{session_id}")
}

/// The `session.prompt` hook: a person's prompt starts the session's wake count over.
pub fn prompted(location: &str, session_id: &str) {
    if let Some(member) = member(location) {
        member.host.storage_remove(&streak_key(session_id));
    }
}

/// The `tool.execute.after` hook for a completed `shell` call at location `location`: watches what `gh pr create`
/// or `git push` started, off the tool call's path (the result never waits on Console, and a failure only skips the
/// watch). A refusal, such as a GitHub sign-in the member hasn't made, is told once per reason.
///
/// Like 2.3.1 this reads the command's `exit` from the result, which the 2.3.1 shell tool reports as `exitCode`: its
/// own results read as unfinished commands, so only a result carrying `exit` is watched.
pub fn shell_completed(location: &str, session_id: &str, input: &Value, output: Option<&Value>) {
    let Some(member) = member(location) else {
        return;
    };
    let Some(command) = input.get("command").and_then(Value::as_str) else {
        return;
    };
    let Some(output) = output else { return };
    let Some(text) = output.get("output").and_then(Value::as_str) else {
        return;
    };
    let exit = match output.get("exit") {
        None => None,
        Some(Value::Number(n)) => n.as_f64(),
        Some(_) => return,
    };
    let Some(target) = shell_target(command, exit, text) else {
        return;
    };
    let session_id = session_id.to_string();
    let forked = member.clone();
    forked.fork(async move {
        let mut body = Map::new();
        body.insert("target".into(), target);
        match create(&member, &session_id, body).await {
            Ok(_) => {}
            Err(Failure::Refused { message, status: 403 }) => {
                let id = format!("msg_watch_{}", &sha256(&format!("{session_id}\n{message}"))[..26]);
                let mut metadata = Map::new();
                metadata.insert("source".into(), json!("console.watch"));
                let notice = Synthetic {
                    session_id: session_id.clone(),
                    id,
                    text: format!(
                        "OpenCode Console didn't watch a pull request or push from this session, so its updates won't wake the session: {message}"
                    ),
                    description: None,
                    metadata,
                    resume: None,
                };
                if let Err(cause) = member.host.synthetic(notice).await {
                    tracing::debug!(cause = ?cause, "skipped watching a shell command's work");
                }
            }
            Err(cause) => tracing::debug!(cause = %cause.message(), "skipped watching a shell command's work"),
        }
    });
}

#[cfg(test)]
mod tests;
