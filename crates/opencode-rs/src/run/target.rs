//! Run target resolution, session selection, and stdin preparation.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use base64::Engine;
use serde_json::{Map, Value, json};

use super::tool_display::normalize;
use super::{
    Format, ModelRef, RunInput, merge_input, parse_model, prepare_file, report_run_error, ui,
};
use crate::client::{Client, ClientError, Req};
use crate::connection;

/// An error carrying the session it happened in (`RunTargetError`).
#[derive(Debug)]
pub(super) struct TargetError(pub(super) String, pub(super) Option<String>);

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TargetError {}

/// How long a message argument waits for other stdin (`PIPED_INPUT_GRACE_MS`).
const PIPED_INPUT_GRACE: std::time::Duration = std::time::Duration::from_millis(1000);

/// `readStdin()`: all of stdin.
async fn read_stdin() -> String {
    tokio::task::spawn_blocking(|| {
        let mut buf = vec![];
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
    .await
    .unwrap_or_default()
}

/// `readStdinIfReady(grace)` (`util/io.ts`): a shell pipe or redirected file is read in full, however slow its
/// producer; any other stdin (the socket spawn's default stdio gives a child) only if it has data or ends within
/// `grace`, otherwise it is left unread.
async fn read_stdin_if_ready(grace: std::time::Duration) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let stat = std::io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .ok()
            .map(std::fs::File::from)
            .and_then(|f| f.metadata().ok());
        if stat.as_ref().is_some_and(|m| m.is_file()) {
            return Some(read_stdin().await);
        }
        let ready = tokio::task::spawn_blocking(move || {
            let mut fds = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for the duration of the call.
            unsafe { libc::poll(&mut fds, 1, grace.as_millis() as i32) > 0 }
        })
        .await
        .unwrap_or(false);
        if ready {
            Some(read_stdin().await)
        } else {
            None
        }
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
        Some(read_stdin().await)
    }
}

pub(super) async fn execute(
    server: &connection::Resolved,
    input: &RunInput,
    exit: Arc<AtomicI32>,
) -> anyhow::Result<()> {
    if input.fork && !input.continue_last && input.session.is_none() {
        anyhow::bail!("--fork requires --continue or --session");
    }
    if input.worktree.is_some() && (input.continue_last || input.session.is_some()) {
        anyhow::bail!(
            "--worktree starts a new session and cannot be combined with --continue or --session"
        );
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let root = std::env::var("PWD")
        .ok()
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|p| {
            std::fs::canonicalize(p)
                .ok()
                .is_some_and(|cp| std::fs::canonicalize(&cwd).ok().is_some_and(|cc| cp == cc))
        })
        .unwrap_or(cwd);
    if std::env::set_current_dir(&root).is_err() {
        anyhow::bail!("Failed to change directory to {}", root.display());
    }
    let local = std::env::current_dir()?.display().to_string();
    let argument = Some(input.message.join(" ")).filter(|m| !m.is_empty());
    // With a message argument, stdin is extra context: a shell pipe is read in full, but the open, silent stdin
    // that spawn's default stdio gives a child must not hold the run.
    let piped = if crate::term::stdin_is_tty() {
        None
    } else if argument.is_some() {
        read_stdin_if_ready(PIPED_INPUT_GRACE).await
    } else {
        Some(read_stdin().await)
    };
    let message = merge_input(argument, piped);
    let Some(message) = message.filter(|m| !m.trim().is_empty()) else {
        anyhow::bail!("You must provide a message")
    };
    let files = input
        .files
        .iter()
        .map(|f| prepare_file(f, &root))
        .collect::<anyhow::Result<Vec<_>>>()?;

    let client = server.client();
    let explicit = input.model.as_deref().map(parse_model).transpose()?;
    let worktree = match &input.worktree {
        None => None,
        Some(name) => Some(create_worktree_location(&client, &local, name.as_deref()).await?),
    };
    if let Some((root, _)) = &worktree {
        ui::println(&[&format!(
            "{}worktree {root}{}",
            ui::TEXT_DIM,
            ui::TEXT_NORMAL
        )]);
    }
    let directory = worktree.as_ref().map(|(_, d)| d.clone()).unwrap_or(local);
    let target = match resolve_target(
        &client,
        &directory,
        input,
        explicit.as_ref(),
        server.service.is_some().then(connection::session_env),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => match e.downcast::<TargetError>() {
            Ok(t) => {
                report_run_error(input.format, &exit, &t.0, t.1.as_deref());
                return Ok(());
            }
            Err(e) => return Err(e),
        },
    };
    let title = match &input.title {
        Some(title) if !target.resume => Some(if title.is_empty() {
            let units: Vec<u16> = message.encode_utf16().collect();
            let head = String::from_utf16_lossy(&units[..units.len().min(50)]);
            format!("{head}{}", if units.len() > 50 { "..." } else { "" })
        } else {
            title.clone()
        }),
        _ => None,
    };
    // Archive before the first prompt is admitted, so the run never reaches an inbox as working or finished.
    let archived = input.archived && (!target.resume || input.fork);
    if title.is_some() || archived {
        let mut body = Map::new();
        if let Some(title) = title {
            body.insert("title".into(), json!(title));
        }
        if archived {
            body.insert("archived".into(), json!(true));
        }
        client
            .call(
                "session.update",
                Req::new()
                    .path("sessionID", &target.session_id)
                    .body(Value::Object(body)),
            )
            .await?;
    }
    let mut texts = vec![message];
    let mut attachments = vec![];
    for f in &files {
        if f.mime == "text/plain" {
            let b64 = &f.url[f.url.find(',').map(|i| i + 1).unwrap_or(0)..];
            let content = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            texts.push(format!(
                "<file name=\"{}\">\n{content}\n</file>",
                f.filename
            ));
        } else {
            attachments.push(json!({"uri": f.url, "name": f.filename}));
        }
    }
    let prompt = Prompt {
        client: client.clone(),
        session_id: target.session_id.clone(),
        directory: target.directory.clone(),
        message: texts.join("\n\n"),
        files: attachments,
        agent: target.agent.clone(),
        model: target.model.clone(),
        thinking: input.thinking,
        format: input.format,
        auto: input.auto,
        standalone: server.standalone.is_some(),
        exit: exit.clone(),
    };
    if let Err(e) = prompt.run().await {
        report_run_error(
            input.format,
            &exit,
            &e.to_string(),
            Some(&target.session_id),
        );
    }
    Ok(())
}

pub(super) struct Target {
    pub(super) session_id: String,
    pub(super) directory: String,
    pub(super) model: Option<Value>,
    pub(super) agent: Option<String>,
    pub(super) resume: bool,
}

/// `SessionTargetMutationError`: the request's own message.
fn mutation(e: ClientError) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

async fn find_session(client: &Client, id: &str) -> anyhow::Result<Option<Value>> {
    match client
        .call("session.get", Req::new().path("sessionID", id))
        .await
    {
        Ok(v) => Ok(v.get("data").cloned()),
        Err(e) if e.tag() == Some("SessionNotFoundError") => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn location_get(client: &Client, directory: Option<&str>) -> Result<Value, ClientError> {
    let req = match directory {
        Some(d) => Req::new().location(d),
        None => Req::new(),
    };
    client.call("location.get", req).await
}

/// `createWorktreeLocation`: a new worktree of the location's project, keeping the caller's subfolder when the
/// worktree has it. `(root, directory)`.
async fn create_worktree_location(
    client: &Client,
    directory: &str,
    name: Option<&str>,
) -> anyhow::Result<(String, String)> {
    let base = location_get(client, Some(directory)).await?;
    let project_dir = base
        .pointer("/project/directory")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut body = Map::new();
    body.insert(
        "projectID".into(),
        base.pointer("/project/id").cloned().unwrap_or(Value::Null),
    );
    body.insert("from".into(), json!(project_dir));
    if let Some(name) = name {
        body.insert("name".into(), json!(name));
    }
    let created = client
        .call("worktree.create", Req::new().body(Value::Object(body)))
        .await
        .map_err(mutation)?;
    let created = created
        .get("directory")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let base_dir = base.get("directory").and_then(Value::as_str).unwrap_or("");
    let subfolder = relative(&project_dir, base_dir);
    if subfolder.is_empty()
        || subfolder.starts_with("..")
        || std::path::Path::new(&subfolder).is_absolute()
    {
        return Ok((created.clone(), created));
    }
    let joined = normalize(&std::path::Path::new(&created).join(&subfolder))
        .display()
        .to_string();
    Ok(match location_get(client, Some(&joined)).await {
        Ok(_) => (created, joined),
        Err(_) => (created.clone(), created),
    })
}

/// `path.relative(from, to)` for absolute POSIX paths.
pub(super) fn relative(from: &str, to: &str) -> String {
    let parts = |p: &str| -> Vec<String> {
        normalize(std::path::Path::new(p))
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    let (a, b) = (parts(from), parts(to));
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out: Vec<String> = std::iter::repeat_n("..".to_string(), a.len() - common).collect();
    out.extend(b[common..].iter().cloned());
    out.join(std::path::MAIN_SEPARATOR_STR)
}

async fn latest_session(client: &Client, location: &Value) -> anyhow::Result<Option<Value>> {
    let dir = location.get("directory").cloned().unwrap_or(Value::Null);
    let mut cursor: Option<String> = None;
    loop {
        let mut req = Req::new()
            .query("directory", dir.clone())
            .query("parentID", Value::Null)
            .query("archived", json!(false))
            .query("limit", json!(50))
            .query("order", json!("desc"));
        if let Some(c) = &cursor {
            req = req.query("cursor", json!(c));
        }
        let page = client.call("session.list", req).await?;
        let data = page
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(s) = data
            .iter()
            .find(|s| s.pointer("/location/directory") == Some(&dir))
        {
            return Ok(Some(s.clone()));
        }
        match page.pointer("/cursor/next").and_then(Value::as_str) {
            Some(n) if !data.is_empty() => cursor = Some(n.to_string()),
            _ => return Ok(None),
        }
    }
}

/// The cancelling run's `session.interrupt` (failures ignored), with `resume`: a wake recorded before the interrupt
/// belongs to the interrupted intent and is claimed by it, which would leave a job's notice queued with no
/// execution to deliver it and the cancel waiting for good; resumed, the notice is delivered and that execution
/// interrupted in turn (upstream sends no `resume`, see `consume`).
pub(super) async fn interrupt(client: Client, session_id: String) {
    let _ = client
        .call(
            "session.interrupt",
            Req::new()
                .path("sessionID", &session_id)
                .query("resume", json!(true)),
        )
        .await;
}

pub(super) async fn fork(client: &Client, id: &str) -> anyhow::Result<Value> {
    Ok(client
        .call(
            "session.fork",
            Req::new().path("sessionID", id).body(json!({})),
        )
        .await
        .map_err(mutation)?
        .get("data")
        .cloned()
        .unwrap_or(Value::Null))
}

/// `resolveSessionTarget`
async fn resolve_target(
    client: &Client,
    directory: &str,
    input: &RunInput,
    explicit: Option<&ModelRef>,
    environment: Option<indexmap::IndexMap<String, String>>,
) -> anyhow::Result<Target> {
    // selectSession
    let mut selected: Option<Value> = None;
    let mut selection_location: Option<Value> = None;
    if let Some(id) = &input.session {
        match find_session(client, id).await? {
            None if input.fork => anyhow::bail!("Session not found"),
            None => {}
            Some(found) => {
                selected = Some(if input.fork {
                    fork(client, id).await?
                } else {
                    found
                })
            }
        }
    } else if input.continue_last {
        let location = location_get(client, Some(directory)).await?;
        match latest_session(client, &location).await? {
            Some(s) => {
                let id = s
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                selected = Some(if input.fork {
                    fork(client, &id).await?
                } else {
                    s
                });
            }
            None => selection_location = Some(location),
        }
    }
    let location = match selection_location {
        Some(l) => l,
        None => {
            let dir = selected
                .as_ref()
                .and_then(|s| {
                    s.pointer("/location/directory")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| directory.to_string());
            location_get(client, Some(&dir)).await?
        }
    };
    // prepare
    let model = match explicit {
        Some(m) => {
            let mut v = json!({"providerID": m.provider_id, "id": m.id});
            if let Some(var) = &m.variant {
                v["variant"] = json!(var);
            }
            Some(v)
        }
        None => selected
            .as_ref()
            .and_then(|s| s.get("model").filter(|m| !m.is_null()).cloned()),
    };
    let model = model.map(|m| {
        let mut out = json!({"providerID": m.get("providerID"), "id": m.get("id")});
        if let Some(v) = m.get("variant").filter(|v| !v.is_null()) {
            out["variant"] = v.clone();
        }
        out
    });
    if explicit.and_then(|m| m.variant.as_ref()).is_some() && model.is_none() {
        return Err(TargetError(
            "Cannot select a variant before selecting a model".into(),
            selected
                .as_ref()
                .and_then(|s| s.get("id").and_then(Value::as_str).map(String::from)),
        )
        .into());
    }
    let agent = input.agent.clone().or_else(|| {
        selected
            .as_ref()
            .and_then(|s| s.get("agent").and_then(Value::as_str).map(String::from))
    });
    let resume = selected.is_some();
    let session = match selected {
        Some(s) => s,
        None => {
            let mut body = Map::new();
            if let Some(id) = &input.session {
                body.insert("id".into(), json!(id));
            }
            if let Some(a) = &agent {
                body.insert("agent".into(), json!(a));
            }
            if let Some(m) = &model {
                body.insert("model".into(), m.clone());
            }
            body.insert(
                "location".into(),
                json!({"directory": location.get("directory")}),
            );
            client
                .call("session.create", Req::new().body(Value::Object(body)))
                .await
                .map_err(mutation)?
                .get("data")
                .cloned()
                .unwrap_or(Value::Null)
        }
    };
    let session_id = session
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(env) = environment {
        client
            .call(
                "session.environment",
                Req::new()
                    .path("sessionID", &session_id)
                    .body(json!({"variables": env})),
            )
            .await
            .map_err(mutation)?;
    }
    Ok(Target {
        directory: location
            .get("directory")
            .and_then(Value::as_str)
            .unwrap_or(directory)
            .to_string(),
        agent: agent.or_else(|| {
            session
                .get("agent")
                .and_then(Value::as_str)
                .map(String::from)
        }),
        session_id,
        model,
        resume,
    })
}

// ---------------------------------------------------------------------------------------------
// prompt execution (`run/noninteractive.ts` `runNonInteractivePrompt`): one prompt to completion,
//
//   admitting → running → settling → waiting for this prompt's jobs → done(exit code)
//   any state + stop signal → cancelling → done

pub(super) struct Prompt {
    pub(super) client: Client,
    pub(super) session_id: String,
    pub(super) directory: String,
    pub(super) message: String,
    pub(super) files: Vec<Value>,
    pub(super) agent: Option<String>,
    pub(super) model: Option<Value>,
    pub(super) thinking: bool,
    pub(super) format: Format,
    pub(super) auto: bool,
    /// The server is private to this run, so MCP input requests in its location are this run's too.
    pub(super) standalone: bool,
    pub(super) exit: Arc<AtomicI32>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Phase {
    Running,
    Settled,
    Cancelling,
}

/// A terminal execution outcome (`Pick<SessionMessageIdle, "id" | "outcome" | "error">`).
#[derive(Clone, Debug)]
pub(super) struct Outcome {
    pub(super) id: String,
    pub(super) outcome: &'static str,
    pub(super) error: Option<Value>,
}

#[derive(Default, Clone)]
pub(super) struct ToolState {
    pub(super) id: String,
    pub(super) timestamp: i64,
    pub(super) name: String,
    pub(super) input: Value,
    pub(super) raw: Option<String>,
    pub(super) call: Option<Value>,
    pub(super) metadata: Value,
}
