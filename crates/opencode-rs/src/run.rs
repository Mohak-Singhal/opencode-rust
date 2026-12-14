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
// tool display (`tui/src/mini/tool.ts` toolInlineInfo)

pub fn canonical_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "task" => "subagent",
        "apply_patch" => "patch",
        n => n,
    }
}

/// Read's JSON page envelope: 2.3.0's `text-page`, utf8 `file` and `list-page` shapes and 2.3.1's `text` and
/// `directory` shapes, since stored rows keep whichever shape wrote them.
pub fn read_display_text(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    if let Some(c) = v.get("content").and_then(Value::as_str)
        && (matches!(
            v.get("type").and_then(Value::as_str),
            Some("text-page" | "text")
        ) || v.get("encoding").and_then(Value::as_str) == Some("utf8"))
    {
        return Some(c.to_string());
    }
    let entries = v.get("entries")?.as_array()?;
    Some(
        entries
            .iter()
            .filter_map(|e| {
                e.as_str()
                    .map(String::from)
                    .or_else(|| e.get("path").and_then(Value::as_str).map(String::from))
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// `toolOutputText(name, content)`
pub fn tool_output_text(name: &str, content: Option<&Value>) -> String {
    let Some(items) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let canonical = canonical_tool_name(name);
    if canonical == "shell" {
        return items
            .iter()
            .find(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|i| i.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
    }
    let joined = items
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|i| {
            i.get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
        })
        .collect::<Vec<_>>()
        .join("\n");
    if canonical == "read" {
        return read_display_text(&joined).unwrap_or(joined);
    }
    joined
}

/// `formatPath(input, {base, forwardSlashes})` (POSIX).
pub fn tool_path(input: &str, directory: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let base = std::path::Path::new(directory);
    let abs = if std::path::Path::new(input).is_absolute() {
        normalize(std::path::Path::new(input))
    } else {
        normalize(&base.join(input))
    };
    let base = normalize(base);
    let formatted = match abs.strip_prefix(&base) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => abs.display().to_string(),
    };
    formatted.replace('\\', "/")
}

fn normalize(p: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn primitive_summary(input: &Map<String, Value>, omit: &[&str]) -> String {
    let entries: Vec<String> = input
        .iter()
        .filter(|(k, v)| {
            !omit.contains(&k.as_str()) && (v.is_string() || v.is_number() || v.is_boolean())
        })
        .map(|(k, v)| {
            format!(
                "{k}={}",
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string())
            )
        })
        .collect();
    if entries.is_empty() {
        String::new()
    } else {
        format!("[{}]", entries.join(", "))
    }
}

fn titlecase(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub struct Inline {
    pub icon: String,
    pub title: String,
    pub description: Option<String>,
    pub block: bool,
    pub body: Option<String>,
}

/// `toolInlineInfo(part, directory)` for a completed/error tool (`SessionMessageAssistantTool`).
pub fn tool_inline_info(tool: &Value, directory: &str) -> Inline {
    let raw_name = tool.get("name").and_then(Value::as_str).unwrap_or("tool");
    let name = canonical_tool_name(raw_name);
    let state = tool.get("state").cloned().unwrap_or(Value::Null);
    let status = state.get("status").and_then(Value::as_str).unwrap_or("");
    let mut input = state
        .get("input")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let raw_input = input.clone();
    let meta = state
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let output = tool_output_text(
        raw_name,
        if status == "completed" || status == "error" {
            state.get("content")
        } else {
            None
        },
    );
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            input
                .get("filePath")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    if ["read", "write", "edit", "lsp"].contains(&name) && !path.is_empty() {
        input.insert("path".into(), json!(path));
    }
    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            input
                .get("subagent_type")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    if name == "subagent" && !agent.is_empty() {
        input.insert("agent".into(), json!(agent));
    }
    let str_of = |m: &Map<String, Value>, k: &str| {
        m.get(k).and_then(Value::as_str).unwrap_or("").to_string()
    };
    let inline = |icon: &str, title: String| Inline {
        icon: icon.into(),
        title,
        description: None,
        block: false,
        body: None,
    };
    let completed = status == "completed";
    let count = |n: i64| format!("{n} match{}", if n == 1 { "" } else { "es" });
    match name {
        "shell" => Inline {
            icon: "$".into(),
            title: str_of(&input, "command"),
            description: None,
            block: true,
            body: completed.then(|| output.trim().to_string()),
        },
        "write" => Inline {
            icon: "←".into(),
            title: format!("Write {}", tool_path(&str_of(&input, "path"), directory)),
            description: None,
            block: true,
            body: completed.then(|| output.clone()),
        },
        "edit" => {
            let file_patch = meta
                .get("files")
                .and_then(Value::as_array)
                .and_then(|f| f.first())
                .and_then(|f| f.get("patch"))
                .and_then(Value::as_str)
                .map(String::from);
            Inline {
                icon: "←".into(),
                title: format!("Edit {}", tool_path(&str_of(&input, "path"), directory)),
                description: None,
                block: true,
                body: file_patch
                    .or_else(|| meta.get("diff").and_then(Value::as_str).map(String::from)),
            }
        }
        "patch" => {
            let n = meta
                .get("files")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            inline(
                "%",
                if n == 0 {
                    "Patch".into()
                } else {
                    format!("Patch {n} file{}", if n == 1 { "" } else { "s" })
                },
            )
        }
        "batch" => {
            let n = input
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            Inline {
                icon: "#".into(),
                title: if n > 0 {
                    format!("Batch {n} tool{}", if n == 1 { "" } else { "s" })
                } else {
                    "Batch".into()
                },
                description: None,
                block: true,
                body: completed.then(|| output.clone()),
            }
        }
        "subagent" => {
            let kind = titlecase(if agent.is_empty() { "unknown" } else { &agent });
            let desc = str_of(&input, "description");
            let icon = if status == "error" {
                "✗"
            } else if status == "running" {
                "•"
            } else {
                "✓"
            };
            Inline {
                icon: icon.into(),
                title: if desc.is_empty() {
                    format!("{kind} Subagent")
                } else {
                    desc.clone()
                },
                description: (!desc.is_empty()).then(|| format!("{kind} Agent")),
                block: false,
                body: None,
            }
        }
        "question" => {
            let n = raw_input
                .get("questions")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            inline(
                "→",
                format!("Asked {n} question{}", if n == 1 { "" } else { "s" }),
            )
        }
        "read" => {
            let mut i = inline(
                "→",
                format!("Read {}", tool_path(&str_of(&input, "path"), directory)),
            );
            let d = primitive_summary(&raw_input, &["path"]);
            i.description = (!d.is_empty()).then_some(d);
            i
        }
        "glob" | "grep" => {
            let root = str_of(&input, "path");
            let title = format!(
                "{} \"{}\"",
                if name == "glob" { "Glob" } else { "Grep" },
                str_of(&input, "pattern")
            );
            let suffix = if root.is_empty() {
                String::new()
            } else {
                format!("in {}", tool_path(&root, directory))
            };
            let matches = meta
                .get(if name == "glob" { "count" } else { "matches" })
                .and_then(Value::as_i64);
            let description = match matches {
                None => suffix,
                Some(m) => format!(
                    "{suffix}{}{}",
                    if suffix.is_empty() { "" } else { " · " },
                    count(m)
                ),
            };
            Inline {
                icon: "✱".into(),
                title,
                description: (!description.is_empty()).then_some(description),
                block: false,
                body: None,
            }
        }
        "list" => {
            let dir = str_of(&input, "path");
            inline(
                "→",
                if dir.is_empty() {
                    "List".into()
                } else {
                    format!("List {}", tool_path(&dir, directory))
                },
            )
        }
        "lsp" => {
            let op = Some(str_of(&input, "operation"))
                .filter(|o| !o.is_empty())
                .unwrap_or_else(|| "request".into());
            let file = tool_path(&str_of(&input, "path"), directory);
            let pos = match (
                input.get("line").and_then(Value::as_i64),
                input.get("character").and_then(Value::as_i64),
            ) {
                (Some(l), Some(c)) => format!(":{l}:{c}"),
                _ => String::new(),
            };
            inline(
                "→",
                if file.is_empty() {
                    format!("LSP {op}")
                } else {
                    format!("LSP {op} {file}{pos}")
                },
            )
        }
        "webfetch" => {
            let url = str_of(&input, "url");
            inline(
                "%",
                if url.is_empty() {
                    "WebFetch".into()
                } else {
                    format!("WebFetch {url}")
                },
            )
        }
        "websearch" => {
            let provider = meta.get("provider").and_then(Value::as_str).unwrap_or("");
            let label = match provider {
                "" => "Web Search".to_string(),
                "opencode" => "Web Search via OpenCode".into(),
                p => format!("Web Search via {}{}", p[..1].to_uppercase(), &p[1..]),
            };
            let q = str_of(&input, "query");
            inline(
                "◈",
                if q.is_empty() {
                    label
                } else {
                    format!("{label} \"{q}\"")
                },
            )
        }
        "skill" => {
            let n = meta
                .get("name")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| str_of(&input, "id"));
            inline("→", format!("Skill \"{n}\""))
        }
        "invalid" => Inline {
            icon: "✗".into(),
            title: "Invalid Tool".into(),
            description: None,
            block: true,
            body: completed.then(|| output.clone()),
        },
        _ => {
            let title = if input.is_empty() {
                "Unknown".to_string()
            } else {
                Value::Object(input.clone()).to_string()
            };
            inline("⚙", format!("{name} {title}"))
        }
    }
}

fn render_tool(tool: &Value, directory: &str) {
    let info = tool_inline_info(tool, directory);
    if info.block {
        ui::empty();
        ui::println(&[
            &format!("{}{}", ui::TEXT_NORMAL, info.icon),
            &format!("{}{}", ui::TEXT_NORMAL, info.title),
        ]);
        if let Some(body) = info.body.filter(|b| !b.trim().is_empty()) {
            ui::println(&[&body]);
        }
        ui::empty();
        return;
    }
    let desc = info
        .description
        .map(|d| format!("{}{d}{}", ui::TEXT_DIM, ui::TEXT_NORMAL))
        .unwrap_or_default();
    ui::println(&[
        &format!("{}{}", ui::TEXT_NORMAL, info.icon),
        &format!("{}{}", ui::TEXT_NORMAL, info.title),
        &desc,
    ]);
}

fn render_tool_error(tool: &Value, directory: &str) {
    let info = tool_inline_info(tool, directory);
    ui::println(&[
        &format!("{}✗", ui::TEXT_NORMAL),
        &format!("{}{} failed", ui::TEXT_NORMAL, info.title),
    ]);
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

/// `opencode run`. A stop signal (SIGINT/SIGTERM) cancels the run's Session and background jobs; the run then
/// returns and `main` exits 130 or 143.
mod shared;
mod target;

use target::*;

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
mod tests {
    use super::*;

    // noninteractive.ts (2.3.1, #64343): a cancelled run does not wait on image or Code Mode jobs.
    #[test]
    fn cancel_does_not_wait_on_image_or_codemode_jobs() {
        let job = |kind: &str| json!({"id": format!("job_{kind}"), "kind": kind});
        assert!(only_uncancellable(&[job("image")]));
        assert!(only_uncancellable(&[job("codemode"), job("image")]));
        assert!(!only_uncancellable(&[job("codemode"), job("shell")]));
        // 2.4.1 (#63666): nor on video jobs.
        assert!(only_uncancellable(&[job("video")]));
        assert!(only_uncancellable(&[
            job("video"),
            job("image"),
            job("codemode")
        ]));
        assert!(!only_uncancellable(&[job("video"), job("subagent")]));
        assert!(!only_uncancellable(&[job("subagent")]));
        assert!(!only_uncancellable(&[]));
    }

    /// Read envelopes of both releases render: 2.3.0's `text-page`, utf8 `file` and `list-page`, 2.3.1's `text` and
    /// `directory`.
    #[test]
    fn read_display_text_reads_old_and_new_shapes() {
        for (envelope, shown) in [
            (
                r#"{"type":"text-page","content":"a\nb","mime":"text/plain","offset":1,"truncated":false}"#,
                "a\nb",
            ),
            (
                r#"{"type":"file","uri":"file:///x","content":"whole","encoding":"utf8","mime":"text/plain"}"#,
                "whole",
            ),
            (
                r#"{"type":"list-page","entries":[{"path":"src/","type":"directory"},{"path":"a.ts","type":"file"}],"truncated":false}"#,
                "src/\na.ts",
            ),
            (
                r#"{"type":"text","content":"a\nb","offset":1,"lineCount":2}"#,
                "a\nb",
            ),
            (
                r#"{"type":"directory","entries":["src/","a.ts"],"next":3}"#,
                "src/\na.ts",
            ),
        ] {
            assert_eq!(
                read_display_text(envelope).as_deref(),
                Some(shown),
                "{envelope}"
            );
        }
        assert_eq!(
            read_display_text(
                r#"{"type":"media","uri":"file:///p.png","mime":"image/png","name":"p.png"}"#
            ),
            None
        );
        assert_eq!(read_display_text("Read file a, lines 1-1\n1: x"), None);
    }

    #[test]
    fn model_refs() {
        let m = parse_model("openrouter/openai/gpt-5#high").unwrap();
        assert_eq!(
            (m.provider_id.as_str(), m.id.as_str(), m.variant.as_deref()),
            ("openrouter", "openai/gpt-5", Some("high"))
        );
        for bad in ["gpt", "/x", "a/", "a/b#", "a#x/b", "a/b#c#d"] {
            assert_eq!(
                parse_model(bad).err().unwrap().to_string(),
                format!("Invalid model reference: {bad}")
            );
        }
    }

    #[test]
    fn message_merging() {
        assert_eq!(
            merge_input(Some("from args".into()), Some("from stdin".into())).unwrap(),
            "from args\nfrom stdin"
        );
        assert_eq!(merge_input(None, Some(String::new())), None);
        assert!(is_binary(&[0, 1]));
        assert!(!is_binary(b"hello\n"));
    }

    #[test]
    fn worktree_subfolders() {
        // `path.relative` joins with the platform separator.
        let sep = |s: &str| s.replace('/', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(relative("/p", "/p"), "");
        assert_eq!(relative("/p", "/p/a/b"), sep("a/b"));
        assert_eq!(relative("/p/a", "/p/b"), sep("../b"));
        assert_eq!(relative("/p", "/q"), sep("../q"));
    }

    fn outcome(id: &str, outcome: &'static str, error: Option<Value>) -> Outcome {
        Outcome {
            id: id.into(),
            outcome,
            error,
        }
    }

    #[test]
    fn final_errors() {
        let idle = |id: &str, outcome: &str| json!({"type": "idle", "id": id, "outcome": outcome});
        let run = |messages: Vec<Value>, background: bool| Projected {
            found: true,
            messages,
            background,
        };
        let failure = json!({"type": "unknown", "message": "Cancelled a request for input this run cannot answer: X"});
        assert_eq!(
            final_error(&run(vec![], false), Some(&failure), &[]),
            Some(failure)
        );
        assert_eq!(
            final_error(
                &Projected {
                    found: false,
                    messages: vec![],
                    background: false
                },
                None,
                &[]
            ),
            Some(json!({"type": "unknown", "message": "Prompt was not promoted"}))
        );
        assert_eq!(
            final_error(&run(vec![], false), None, &[]),
            Some(json!({"type": "unknown", "message": "Session ended without a recorded outcome"}))
        );
        assert_eq!(
            final_error(
                &run(
                    vec![idle("msg_1", "succeeded"), idle("msg_2", "failed")],
                    false
                ),
                None,
                &[]
            ),
            None
        );
        // With a background wait, every idle marker counts.
        assert_eq!(
            final_error(
                &run(
                    vec![idle("msg_1", "succeeded"), idle("msg_2", "failed")],
                    true
                ),
                None,
                &[]
            ),
            Some(json!({"type": "unknown", "message": "Session failed"}))
        );
        let err = json!({"type": "provider", "message": "boom"});
        assert_eq!(
            final_error(
                &run(vec![idle("msg_1", "failed")], false),
                None,
                &[outcome("msg_1", "failed", Some(err.clone()))]
            ),
            Some(err)
        );
        assert_eq!(
            final_error(&run(vec![idle("msg_1", "interrupted")], false), None, &[]),
            Some(json!({"type": "aborted", "message": "Session interrupted"}))
        );
        // Without stored markers, the live outcomes decide.
        assert_eq!(
            final_error(
                &run(vec![], false),
                None,
                &[outcome("msg_1", "succeeded", None)]
            ),
            None
        );
    }

    #[test]
    fn terminal_outcomes() {
        let e = json!({"id": "evt_1", "type": "session.execution.interrupted", "data": {"sessionID": "ses_1", "reason": "user"}});
        let o = terminal_outcome(&e).unwrap();
        assert_eq!((o.id.as_str(), o.outcome), ("msg_1", "interrupted"));
        assert_eq!(
            o.error,
            Some(json!({"type": "aborted", "message": "Session interrupted: user"}))
        );
        assert!(
            terminal_outcome(&json!({"id": "evt_2", "type": "session.step.ended", "data": {}}))
                .is_none()
        );
    }

    #[test]
    fn inline_info() {
        let tool = json!({"name": "bash", "state": {"status": "completed", "input": {"command": "ls"}, "content": [{"type": "text", "text": "a\n"}, {"type": "text", "text": "status"}]}});
        let i = tool_inline_info(&tool, "/w");
        assert_eq!(
            (i.icon.as_str(), i.title.as_str(), i.body.as_deref()),
            ("$", "ls", Some("a"))
        );
        let read = json!({"name": "read", "state": {"status": "completed", "input": {"filePath": "/w/src/a.rs", "offset": 2}}});
        let i = tool_inline_info(&read, "/w");
        assert_eq!(
            (i.title.as_str(), i.description.as_deref()),
            ("Read src/a.rs", Some("[filePath=/w/src/a.rs, offset=2]"))
        );
        let grep = json!({"name": "grep", "state": {"status": "completed", "input": {"pattern": "x", "path": "/w/src"}, "metadata": {"matches": 1}}});
        assert_eq!(
            tool_inline_info(&grep, "/w").description.as_deref(),
            Some("in src · 1 match")
        );
        let other = json!({"name": "mcp_x", "state": {"status": "completed", "input": {}}});
        assert_eq!(tool_inline_info(&other, "/w").title, "mcp_x Unknown");
    }
}
