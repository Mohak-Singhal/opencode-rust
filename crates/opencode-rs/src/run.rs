//! `opencode run` (`handlers/run.ts`, `run/run.ts`, `run/noninteractive.ts`, `session-target.ts`, `util/io.ts`):
//! a non-interactive prompt against the server, streaming SSE events to stdout/stderr, waiting for the background
//! jobs it started, and cancelling its Session and jobs on SIGINT/SIGTERM.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use base64::Engine;
use futures::FutureExt;
use oc_util::Global;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::cli::parse::Input;
use crate::client::{Client, ClientError, EventStream, Req};
use crate::connection::{self, Args};
use crate::term::{EOL, write_stderr, write_stdout};

const GLOBAL_FORM_SESSION_ID: &str = "global";
const QUESTION_CANCELLED_FEEDBACK: &str = "This non-interactive run cannot ask the user questions, so the question was cancelled. Continue without an answer; make reasonable assumptions and state them.";
const PERMISSION_REJECTED_FEEDBACK: &str = "This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action.";
const ATTACH_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;

// ---------------------------------------------------------------------------------------------
// UI (`run/ui.ts`) — everything on stderr

pub mod ui {
    use super::*;
    pub const TEXT_DIM: &str = "\x1b[90m";
    pub const TEXT_NORMAL: &str = "\x1b[0m";
    pub const TEXT_WARNING_BOLD: &str = "\x1b[93m\x1b[1m";
    pub const TEXT_DANGER_BOLD: &str = "\x1b[91m\x1b[1m";

    static BLANK: AtomicBool = AtomicBool::new(false);

    pub fn println(parts: &[&str]) {
        write_stderr(&format!("{}{EOL}", parts.join(" ")));
    }

    /// Prints `\x1b[0m` + EOL only on the first call in the process.
    pub fn empty() {
        if BLANK.swap(true, Ordering::SeqCst) {
            return;
        }
        println(&[TEXT_NORMAL]);
    }

    pub fn error(message: &str) {
        let message = message.strip_prefix("Error: ").unwrap_or(message);
        println(&[&format!("{TEXT_DANGER_BOLD}Error: {TEXT_NORMAL}{message}")]);
    }
}

// ---------------------------------------------------------------------------------------------
// model refs (`Model.Ref.parse`)

pub struct ModelRef {
    pub provider_id: String,
    pub id: String,
    pub variant: Option<String>,
}

pub fn parse_model(input: &str) -> anyhow::Result<ModelRef> {
    let invalid = || anyhow::anyhow!("Invalid model reference: {input}");
    let slash = input.find('/').filter(|i| *i > 0).ok_or_else(invalid)?;
    let provider = &input[..slash];
    let rest = &input[slash + 1..];
    let (id, variant) = match rest.find('#') {
        Some(h) => (&rest[..h], Some(&rest[h + 1..])),
        None => (rest, None),
    };
    if id.is_empty() || provider.contains('#') {
        return Err(invalid());
    }
    if let Some(v) = variant
        && (v.is_empty() || v.contains('#'))
    {
        return Err(invalid());
    }
    Ok(ModelRef {
        provider_id: provider.into(),
        id: id.into(),
        variant: variant.map(String::from),
    })
}

// ---------------------------------------------------------------------------------------------
// input preparation

/// `mergeInput(message, piped)`
pub fn merge_input(message: Option<String>, piped: Option<String>) -> Option<String> {
    match (message, piped) {
        (None, p) => p.filter(|p| !p.is_empty()),
        (Some(m), None) => Some(m),
        (Some(m), Some(p)) if p.is_empty() => Some(m),
        (Some(m), Some(p)) => Some(format!("{m}\n{p}")),
    }
}

pub fn is_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.contains(&0) {
        return true;
    }
    let odd = bytes
        .iter()
        .filter(|b| **b < 9 || (**b > 13 && **b < 32))
        .count();
    odd as f64 / bytes.len() as f64 > 0.3
}

#[derive(Clone, Debug)]
pub struct FilePart {
    pub url: String,
    pub filename: String,
    pub mime: String,
}

pub fn prepare_file(input: &str, root: &std::path::Path) -> anyhow::Result<FilePart> {
    let file = root.join(input);
    let meta = std::fs::metadata(&file).map_err(|_| anyhow::anyhow!("File not found: {input}"))?;
    if !meta.is_file() || meta.len() > ATTACH_FILE_MAX_BYTES {
        anyhow::bail!(
            "Cannot attach a directory, special file, or file larger than 10 MiB: {input}"
        );
    }
    let bytes = std::fs::read(&file).map_err(|_| anyhow::anyhow!("File not found: {input}"))?;
    let detected = mime_guess::from_path(&file)
        .first()
        .map(|m| m.essence_str().to_string())
        .unwrap_or_else(|| "application/octet-stream".into());
    let mime = if detected.starts_with("image/") || detected == "application/pdf" {
        detected
    } else if !is_binary(&bytes) && std::str::from_utf8(&bytes).is_ok() {
        "text/plain".into()
    } else {
        detected
    };
    Ok(FilePart {
        url: format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        ),
        filename: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        mime,
    })
}

// ---------------------------------------------------------------------------------------------
// entry (`handlers/run.ts`, `run/run.ts`)

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Default,
    Json,
}

/// `reportRunError(input, message, sessionID)`
fn report_run_error(format: Format, exit: &AtomicI32, message: &str, session: Option<&str>) {
    exit.store(1, Ordering::SeqCst);
    if format == Format::Json {
        let line = json!({
            "type": "error",
            "timestamp": chrono::Utc::now().timestamp_millis(),
            "sessionID": session.unwrap_or(""),
            "error": {"type": "unknown", "message": message},
        });
        write_stdout(&format!("{line}\n"));
        return;
    }
    ui::error(message);
}

mod consumer;
mod jobs;
mod lifecycle;
mod render;
mod shared;
mod target;
mod tool_display;

use target::*;
pub use tool_display::*;

/// `opencode run`. A stop signal (SIGINT/SIGTERM) cancels the run's Session and background jobs; the run then
/// returns and `main` exits 130 or 143.
pub async fn run(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let format = if input.str("format").as_deref() == Some("json") {
        Format::Json
    } else {
        Format::Default
    };
    let exit = Arc::new(AtomicI32::new(-1));
    // A one-off run uses the background service when it is already up, but never leaves a new one running.
    let args = Args {
        server: input.str("server"),
        standalone: input.flag("standalone"),
        mismatch: None,
        autostart: Some(false),
        on_start: None,
    };
    let server = match connection::resolve(global, args).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(cause = %e, "run could not resolve its server");
            report_run_error(format, &exit, &e.to_string(), None);
            return Ok(1);
        }
    };
    let opts = RunInput {
        message: input.list("message"),
        continue_last: input.flag("continue"),
        session: input.str("session"),
        fork: input.flag("fork"),
        worktree: input.optional_value("worktree"),
        model: input.str("model"),
        agent: input.str("agent"),
        format,
        files: input.list("file"),
        title: input.str("title"),
        archived: input.flag("archived"),
        thinking: input.flag("thinking"),
        auto: input.flag("auto") || input.flag("yolo") || input.flag("dangerouslySkipPermissions"),
    };
    // `runNonInteractive`: any failure is reported as a run error.
    if let Err(e) = execute(&server, &opts, exit.clone()).await {
        report_run_error(format, &exit, &e.to_string(), None);
    }
    drop(server);
    let code = exit.load(Ordering::SeqCst);
    Ok(if code < 0 { 0 } else { code })
}

struct RunInput {
    message: Vec<String>,
    continue_last: bool,
    session: Option<String>,
    fork: bool,
    /// `--worktree` (`Some(None)`) or `--worktree=<name>`.
    worktree: Option<Option<String>>,
    model: Option<String>,
    agent: Option<String>,
    format: Format,
    files: Vec<String>,
    title: Option<String>,
    archived: bool,
    thinking: bool,
    auto: bool,
}

/// The renderer's own state (`renderer(input)`).
#[derive(Default)]
struct Render {
    starts: HashMap<String, (String, i64)>,
    tools: HashMap<String, ToolState>,
    /// `true` once the step ended.
    steps: HashMap<String, bool>,
    /// The session can go idle before the last live events arrive; reconcile prints what they missed.
    printed: HashMap<String, String>,
}

struct State {
    phase: Phase,
    promoted: bool,
    failure: Option<Value>,
    outcomes: Vec<Outcome>,
    /// Sessions in this run's tree that own jobs; an execution ending in one can change background state.
    job_sessions: indexmap::IndexSet<String>,
    owned: HashMap<String, bool>,
}

/// `state.ended`: a deferred replaced each time it resolves (a terminal execution event of a job session), or
/// rejected when the event stream fails.
#[derive(Clone, Default)]
struct Ended {
    generation: u64,
    error: Option<String>,
}

type Admission =
    futures::future::Shared<futures::future::BoxFuture<'static, Result<Value, String>>>;

struct Shared {
    p: Prompt,
    message_id: String,
    state: Mutex<State>,
    render: tokio::sync::Mutex<Render>,
    ended: tokio::sync::watch::Sender<Ended>,
    admission: Mutex<Option<Admission>>,
    /// Set once the run is over (`controller.abort()`): the stream ending is no failure then.
    closed: AtomicBool,
    /// The event consumer and the lifecycle, stopped once the run is over: the consumer's event stream (and a
    /// cancelled lifecycle's pending request) would otherwise hold the private server's shutdown open.
    tasks: Mutex<
        Vec<(
            tokio::task::AbortHandle,
            futures::future::BoxFuture<'static, ()>,
        )>,
    >,
}

fn part_id(event_id: &str) -> String {
    format!("prt_{}", event_id.strip_prefix("evt_").unwrap_or(event_id))
}

fn projected_part_id(message_id: &str, part: &str) -> String {
    format!(
        "prt_{}_{part}",
        message_id.strip_prefix("msg_").unwrap_or(message_id)
    )
}

fn key(a: &str, b: impl std::fmt::Display) -> String {
    format!("{a}\u{0}{b}")
}

fn to_millis(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().map(|f| f as i64).unwrap_or(0),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|d| d.timestamp_millis())
            .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis()),
        _ => chrono::Utc::now().timestamp_millis(),
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn put(m: &mut Map<String, Value>, k: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v.clone());
    }
}

/// `terminalOutcome(event)`
/// After a cancel, whether every job still pending is one the API can't cancel (image, video and, 2.3.1, Code Mode
/// jobs): waiting on them would only hold the exit.
fn only_uncancellable(jobs: &[Value]) -> bool {
    !jobs.is_empty()
        && jobs.iter().all(|j| {
            matches!(
                j.get("kind").and_then(Value::as_str),
                Some("image" | "video" | "codemode")
            )
        })
}

fn terminal_outcome(event: &Value) -> Option<Outcome> {
    let id =
        oc_schema::id::message_from_event(event.get("id").and_then(Value::as_str).unwrap_or(""));
    let data = event.get("data").unwrap_or(&Value::Null);
    match event.get("type").and_then(Value::as_str)? {
        "session.execution.succeeded" => Some(Outcome {
            id,
            outcome: "succeeded",
            error: None,
        }),
        "session.execution.failed" => Some(Outcome {
            id,
            outcome: "failed",
            error: data.get("error").cloned(),
        }),
        "session.execution.interrupted" => {
            let reason = match data.get("reason") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "undefined".into(),
            };
            Some(Outcome {
                id,
                outcome: "interrupted",
                error: Some(
                    json!({"type": "aborted", "message": format!("Session interrupted: {reason}")}),
                ),
            })
        }
        _ => None,
    }
}

/// The projected messages after this run's prompt (`projectedMessages`): `(found, messages)`.
struct Projected {
    found: bool,
    messages: Vec<Value>,
    background: bool,
}

/// `finalError(run, state)`: the run's exit code comes from here alone.
fn final_error(run: &Projected, failure: Option<&Value>, outcomes: &[Outcome]) -> Option<Value> {
    if let Some(f) = failure {
        return Some(f.clone());
    }
    if !run.found {
        return Some(json!({"type": "unknown", "message": "Prompt was not promoted"}));
    }
    let idles: Vec<Outcome> = run
        .messages
        .iter()
        .filter(|m| m.get("type").and_then(Value::as_str) == Some("idle"))
        .map(|m| Outcome {
            id: m
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            outcome: match m.get("outcome").and_then(Value::as_str) {
                Some("succeeded") => "succeeded",
                Some("failed") => "failed",
                Some("interrupted") => "interrupted",
                _ => "unknown",
            },
            error: m.get("error").filter(|e| !e.is_null()).cloned(),
        })
        .collect();
    let recorded: &[Outcome] = if idles.is_empty() { outcomes } else { &idles };
    // The first marker closes this prompt's turn. Later ones count only as replies woken by this prompt's
    // background jobs; otherwise they belong to other prompts, possibly from another client.
    let turns = if run.background {
        recorded
    } else {
        &recorded[..recorded.len().min(1)]
    };
    let Some(last) = turns
        .iter()
        .find(|t| t.outcome != "succeeded")
        .or_else(|| turns.first())
    else {
        return Some(
            json!({"type": "unknown", "message": "Session ended without a recorded outcome"}),
        );
    };
    if last.outcome == "succeeded" {
        return None;
    }
    let fallback = json!({"type": if last.outcome == "failed" { "unknown" } else { "aborted" }, "message": format!("Session {}", last.outcome)});
    Some(
        last.error
            .clone()
            .or_else(|| {
                outcomes
                    .iter()
                    .find(|t| t.id == last.id)
                    .and_then(|t| t.error.clone())
            })
            .unwrap_or(fallback),
    )
}

impl Prompt {
    pub(super) async fn run(self) -> anyhow::Result<()> {
        let mut stream = self.client.subscribe().await?;
        match stream.next().await {
            None => anyhow::bail!("Event stream disconnected before prompt admission"),
            Some(Err(e)) => return Err(e.into()),
            Some(Ok(_)) => {}
        }
        let shared = Arc::new(Shared {
            message_id: oc_schema::id::message(),
            state: Mutex::new(State {
                phase: Phase::Running,
                promoted: false,
                failure: None,
                outcomes: vec![],
                job_sessions: [self.session_id.clone()].into_iter().collect(),
                owned: HashMap::new(),
            }),
            p: self,
            render: tokio::sync::Mutex::new(Render::default()),
            ended: tokio::sync::watch::channel(Ended::default()).0,
            admission: Mutex::new(None),
            closed: AtomicBool::new(false),
            tasks: Mutex::new(vec![]),
        });
        let result = shared.clone().settle(stream).await;
        // `finally`: the consumer stops reading and its event stream is closed.
        shared.stop_tasks().await;
        result.map_err(|e| anyhow::anyhow!(e))
    }
}

#[cfg(test)]
mod tests;
