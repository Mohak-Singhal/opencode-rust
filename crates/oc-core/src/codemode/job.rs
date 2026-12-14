//! Background slow Code Mode scripts (`core/src/codemode/job.ts`, 2.3.1 #64343, behind `full_codemode`).
//!
//! A session's `execute` call runs as a `codemode` job. Still running after [`FOREGROUND`], or moved by a
//! session-wide background request, it leaves the step with a receipt, and its result arrives later in the session
//! as a `<codemode>` synthetic message. Nested waits inside the script (a shell command's job) don't hold the
//! session (`Job.BlockingParent`), and the script's progress stops once it detaches.

use std::sync::Arc;

use futures::future::BoxFuture;
use oc_schema::{Metadata, ToolContent};
use oc_tools::host::{JobBlockResult, JobRecovery, JobStatus};
use oc_tools::tool::ToolErrorKind;
use oc_tools::{ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::app::App;

pub const KIND: &str = "codemode";
pub const TITLE: &str = "Code Mode script";
/// How long a session's `execute` call waits for its script before moving it to the background.
pub const FOREGROUND: std::time::Duration = std::time::Duration::from_secs(120);

/// Upstream `CodeModeJob.Options`: per-call maximum foreground wait and immediate background.
#[derive(Clone, Default)]
pub struct Options {
    pub timeout_ms: Option<u64>,
    pub background: bool,
    /// Existing durable notification ID when recovering a planned handoff.
    pub notification_id: Option<String>,
    /// Persistent REPL service to mark this job background in (leaf-1.2.2).
    pub repl: Option<Arc<crate::codemode::repl::ReplService>>,
}

/// A new script's job ID (`cm_<ascending>`).
pub fn id() -> String {
    oc_schema::id::ascending("cm")
}

/// The `<background-result kind="codemode">` notice of a settled (or, after a restart, interrupted) script: `(description, text, metadata)`.
pub fn notice(
    id: &str,
    status: JobStatus,
    output: Option<&str>,
    error: Option<&str>,
) -> (String, String, Metadata) {
    let state = if status == JobStatus::Running {
        "cancelled"
    } else {
        status.as_str()
    };
    let body = if status == JobStatus::Running {
        "Interrupted by server restart."
    } else {
        output.or(error).unwrap_or(state)
    };
    let mut metadata = Metadata::new();
    metadata.insert("source".into(), json!("codemode"));
    metadata.insert("jobID".into(), json!(id));
    metadata.insert("state".into(), json!(state));
    // The notice's description is the short "Script" (2.4.1, #64741); the job keeps its longer title.
    (
        "Script".into(),
        oc_tools::background_result::render(
            &format!("kind=\"codemode\" id=\"{id}\" state=\"{state}\""),
            body,
        ),
        metadata,
    )
}

/// The receipt a backgrounded script's call returns.
pub fn receipt(id: &str) -> ToolResult {
    let text = format!("Script {id} is still running; its result will arrive in this session.");
    let mut metadata = Metadata::new();
    metadata.insert("jobID".into(), json!(id));
    ToolResult {
        content: vec![ToolContent::Text { text: text.clone() }],
        output: Some(json!({ "output": text, "toolCalls": [], "files": [] })),
        metadata: Some(metadata),
    }
}

/// The location's output limits and the data directory, for the job's text (`ToolOutput.truncate`/`save`).
#[derive(Clone)]
pub struct Output {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub data: std::path::PathBuf,
}

impl Output {
    fn truncate_result(&self, result: ToolResult) -> ToolResult {
        oc_tools::tool_output::truncate(result, self.max_lines, self.max_bytes, &self.data)
    }

    fn truncate(&self, text: String) -> String {
        text_of(&self.truncate_result(ToolResult::text(text)))
    }
}

fn text_of(result: &ToolResult) -> String {
    let mut parts = result.content.iter().filter_map(|part| match part {
        ToolContent::Text { text } => Some(text.as_str()),
        _ => None,
    });
    let Some(first) = parts.next() else {
        return String::new();
    };
    let Some(second) = parts.next() else {
        return first.to_string();
    };
    std::iter::once(first)
        .chain(std::iter::once(second))
        .chain(parts)
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_single_untruncated_text_part(result: &ToolResult) -> bool {
    !result
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.contains_key("truncated"))
        && result
            .content
            .iter()
            .filter(|part| matches!(part, ToolContent::Text { .. }))
            .take(2)
            .count()
            == 1
}

type Exit = Result<ToolResult, ToolError>;
pub type Execute = Box<dyn FnOnce(ToolContext) -> BoxFuture<'static, Exit> + Send>;

/// Whether the call's progress may still reach its row: cleared once the script detaches.
#[derive(Default)]
struct Attached {
    detached: parking_lot::Mutex<bool>,
}

/// Cancels the script's job when the call is dropped while it still waits for it (`onInterrupt` → `jobs.cancel`).
struct CancelOnDrop {
    app: Arc<App>,
    id: String,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.app.jobs.cancel(&self.id);
        }
    }
}

/// `CodeModeJob.execute`: runs a session's `execute` call as the job `id`. `ctx.host` is the host the script's
/// tools use, whose waits name `id` as their blocking parent.
pub async fn run(
    app: Arc<App>,
    id: String,
    ctx: ToolContext,
    output: Output,
    execute: Execute,
    options: Options,
) -> Exit {
    let session_id = ctx.session_id.clone();
    let (result_tx, mut result_rx) = tokio::sync::watch::channel::<Option<Exit>>(None);
    let attached = Arc::new(Attached::default());
    let job_ctx = {
        let mut job_ctx = ctx.clone();
        let progress = ctx.progress.clone();
        let attached = attached.clone();
        job_ctx.progress = Arc::new(move |mut update: Metadata| {
            let detached = attached.detached.lock();
            if !*detached {
                // The background flag tells clients this script can move to the background (2.4.1).
                update.insert("background".into(), Value::Bool(true));
                progress(update);
            }
        });
        // The script belongs to its job from here: the call's interruption reaches it only by cancelling the job.
        job_ctx.cancel = CancellationToken::new();
        job_ctx.stop = oc_tools::Stop::none();
        job_ctx
    };
    let run_output = output.clone();
    let parked_repl = options.repl.clone();
    let parked_session = session_id.clone();
    let parked_id = id.clone();
    let run = Box::pin(async move {
        let cancel = job_ctx.cancel.clone();
        let _interrupt = cancel.clone().drop_guard();
        match execute(job_ctx).await {
            Err(error) => {
                // A planned PTY handoff stores a resumable cell snapshot before the execute future is interrupted.
                // Keep this job (and its durable Running row) parked while that snapshot exists. Parking only
                // returns when a failed handoff released the job: no next server will report this script, so it
                // settles as failed rather than leaving its notice to a restart (#68400).
                let mut parked = false;
                if error.kind == ToolErrorKind::Interrupted
                    && let Some(repl) = parked_repl
                    && repl.has_suspended_run(&parked_session, &parked_id)
                {
                    parked = true;
                    while repl.has_suspended_run(&parked_session, &parked_id) {
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                }
                let _ = result_tx.send(Some(Err(error.clone())));
                if parked {
                    Err("Interrupted by server restart.".into())
                } else if error.kind == ToolErrorKind::Interrupted {
                    Err(error.message)
                } else {
                    Err(run_output.truncate(error.model_message()))
                }
            }
            Ok(result) => {
                // For one not-yet-truncated text part, bound the result itself and reuse its text as the job body.
                // This avoids rebuilding a text-only result and running the output trimmer a second time.
                let (result, body) = if has_single_untruncated_text_part(&result) {
                    let bounded = run_output.truncate_result(result);
                    let body = text_of(&bounded);
                    (bounded, body)
                } else {
                    let body = run_output.truncate(text_of(&result));
                    (result, body)
                };
                let _ = result_tx.send(Some(Ok(result.clone())));
                let failed = result.metadata.as_ref().and_then(|m| m.get("error"))
                    == Some(&Value::Bool(true));
                if failed { Err(body) } else { Ok(body) }
            }
        }
    });
    let mut started = Metadata::new();
    started.insert("background".into(), Value::Bool(true));
    ctx.progress(started);
    app.jobs.start_input(crate::job::StartInput {
        id: id.clone(),
        kind: KIND.into(),
        title: Some(TITLE.into()),
        metadata_session: None,
        recovery: Some(JobRecovery::Codemode {
            session_id: session_id.clone(),
            job_id: id.clone(),
        }),
        notification_id: options.notification_id.clone(),
        background: false,
        run,
    });
    let mut cancel_job = CancelOnDrop {
        app: app.clone(),
        id: id.clone(),
        armed: true,
    };
    let blocked = if options.background {
        None
    } else {
        tokio::select! {
            blocked = tokio::time::timeout(options.timeout_ms.map(std::time::Duration::from_millis).unwrap_or(FOREGROUND), app.jobs.block(&id, &session_id)) => blocked.ok().flatten(),
            _ = ctx.cancel.cancelled() => {
                // Dropping the guard cancels the job.
                return Err(ToolError::interrupted());
            }
        }
    };
    if let Some(JobBlockResult::Finished(info)) = &blocked {
        cancel_job.armed = false;
        if let Some(repl) = &options.repl {
            repl.unmark_background(&id);
        }
        // A cancelled job's run ends interrupted, so waiting on its result would deadlock when the
        // stop came from inside a child agent (#68387): the call ends interrupted at once.
        if info.status == JobStatus::Cancelled {
            return Err(ToolError::interrupted());
        }
        // A job cancelled before its script settled has no result: the call ends interrupted.
        let settled = result_rx
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|exit| exit.clone());
        return settled.unwrap_or_else(|| Err(ToolError::interrupted()));
    }
    let job = app.jobs.background(&id);
    cancel_job.armed = false;
    if let Some(repl) = &options.repl
        && ctx.config.codemode_repl
    {
        repl.mark_background(&session_id, &id);
    }
    let Some(notification_id) = job.and_then(|job| job.notification_id) else {
        return Err(ToolError::interrupted());
    };
    // The last progress update is out before the tool row becomes terminal.
    *attached.detached.lock() = true;
    tokio::spawn(report(
        app,
        id.clone(),
        session_id,
        notification_id,
        result_rx,
        output,
    ));
    Ok(receipt(&id))
}

/// Admits the script's result in its session once its job settles, and acknowledges the job's row.
async fn report(
    app: Arc<App>,
    id: String,
    session_id: String,
    notification_id: String,
    mut result: tokio::sync::watch::Receiver<Option<Exit>>,
    output: Output,
) {
    let Some(info) = app.jobs.wait(&id).await else {
        return;
    };
    // Session removal or worker teardown cancels the job and removes its outbox row: silent. A caller
    // cancel is reported like any other outcome (#68400).
    let caller_cancelled =
        info.status == JobStatus::Cancelled && app.jobs.is_cancelled_by_caller(&id);
    if info.status == JobStatus::Cancelled && !caller_cancelled {
        return;
    }
    // Synthetic messages carry text: the script's file results are saved instead of put in its inbox as base64.
    // A caller-cancelled run may never send its result (its future is dropped with the cancel), so the
    // cancelled notice is built from the job info alone.
    let exit = if caller_cancelled {
        None
    } else {
        result
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|exit| exit.clone())
    };
    let files: Vec<(String, String)> = match &exit {
        Some(Ok(result)) => result
            .content
            .iter()
            .filter_map(|part| match part {
                ToolContent::File { uri, mime, .. } => Some((uri.clone(), mime.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let paths: Vec<String> = files
        .iter()
        .map(|(uri, mime)| save(&output, uri, mime))
        .collect();
    let message = if paths.is_empty() {
        notice(
            &id,
            info.status,
            info.output.as_deref(),
            info.error.as_deref(),
        )
    } else {
        let mut lines: Vec<String> = info
            .output
            .clone()
            .or(info.error.clone())
            .into_iter()
            .collect();
        lines.extend(paths);
        let body = output.truncate(lines.join("\n"));
        notice(&id, info.status, Some(&body), None)
    };
    deliver(&app, &session_id, &notification_id, message).await;
}

/// `output.save` of a file result: a data URI's bytes under the tool-output directory, any other URI as is.
fn save(output: &Output, uri: &str, mime: &str) -> String {
    let prefix = format!("data:{mime};base64,");
    let Some(data) = uri.strip_prefix(&prefix) else {
        return uri.to_string();
    };
    let extension = oc_tools::mime::extension(mime)
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    use base64::Engine as _;
    let saved = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()
        .and_then(|bytes| oc_tools::tool_output::save(&output.data, &bytes, &extension).ok());
    match saved {
        Some(path) => path.to_string_lossy().into_owned(),
        None => format!("Could not save {mime} attachment."),
    }
}

/// Admits the notice (from the call's own context, so at the session's location) and wakes the session.
async fn deliver(
    app: &Arc<App>,
    session_id: &str,
    notification_id: &str,
    (description, text, metadata): (String, String, Metadata),
) {
    let admitted = app
        .sessions
        .synthetic(
            session_id,
            Some(notification_id.to_string()),
            text,
            Some(description),
            Some(metadata),
            None,
        )
        .await;
    match admitted {
        Ok(_) => {
            if let (Some(c), Ok(session)) = (app.coordinator.get(), app.sessions.get(session_id))
                && session.revert.is_none()
            {
                c.wake(session_id, crate::inbox::Scope::Input);
            }
        }
        Err(crate::session::SessionError::NotFound(_)) => {}
        Err(error) => {
            tracing::warn!(sessionID = session_id, error = %error, "failed to report a Code Mode script");
            return;
        }
    }
    app.jobs.complete_background(notification_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn single_text_result_uses_the_bounding_fast_path_only_when_not_already_truncated() {
        let single = ToolResult::text("one part");
        assert!(has_single_untruncated_text_part(&single));
        assert_eq!(text_of(&single), "one part");

        let mut already_bounded = ToolResult::text("one part");
        let mut metadata = Metadata::new();
        metadata.insert("truncated".into(), json!(false));
        already_bounded.metadata = Some(metadata);
        assert!(!has_single_untruncated_text_part(&already_bounded));

        let mut multiple = ToolResult::text("first");
        multiple.content.push(ToolContent::Text {
            text: "second".into(),
        });
        assert!(!has_single_untruncated_text_part(&multiple));
        assert_eq!(text_of(&multiple), "first\nsecond");
    }

    #[test]
    fn notices() {
        let (description, text, metadata) =
            notice("cm_1", JobStatus::Completed, Some("result: done"), None);
        assert_eq!(description, "Script");
        assert_eq!(
            text,
            "<background-result kind=\"codemode\" id=\"cm_1\" state=\"completed\">\nresult: done\n</background-result>"
        );
        assert_eq!(
            serde_json::to_value(metadata).unwrap(),
            json!({ "source": "codemode", "jobID": "cm_1", "state": "completed" })
        );
        // A failed script reports its error; one still running at a restart was interrupted by it.
        assert_eq!(
            notice("cm_2", JobStatus::Error, None, Some("boom")).1,
            "<background-result kind=\"codemode\" id=\"cm_2\" state=\"error\">\nboom\n</background-result>"
        );
        assert_eq!(
            notice("cm_3", JobStatus::Running, Some("partial"), None).1,
            "<background-result kind=\"codemode\" id=\"cm_3\" state=\"cancelled\">\nInterrupted by server restart.\n</background-result>"
        );
        assert_eq!(
            notice("cm_4", JobStatus::Cancelled, None, None).1,
            "<background-result kind=\"codemode\" id=\"cm_4\" state=\"cancelled\">\ncancelled\n</background-result>"
        );
        let receipt = receipt("cm_5");
        assert_eq!(
            receipt.output,
            Some(
                json!({ "output": "Script cm_5 is still running; its result will arrive in this session.", "toolCalls": [], "files": [] })
            )
        );
        assert_eq!(
            serde_json::to_value(receipt.metadata).unwrap(),
            json!({ "jobID": "cm_5" })
        );
        assert!(id().starts_with("cm_"));
    }

    #[tokio::test]
    async fn recovered_job_keeps_its_job_and_notification_ids_in_background() {
        let temp = tempfile::tempdir().unwrap();
        let mut global = oc_util::Global::resolve();
        global.data = temp.path().join("data");
        std::fs::create_dir_all(&global.data).unwrap();
        let db =
            oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
        let app = App::new(global, db, "test");
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let host = Arc::new(crate::host::CoreHost {
            app: app.clone(),
            skills: Arc::new(Vec::new()),
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
            mcp: None,
            location: None,
            engine: None,
            blocking_parent: None,
            opencode_api_enabled: false,
        });
        let ctx = ToolContext {
            automation_id: None,
            session_id: "ses_recovered".into(),
            message_id: "msg_original".into(),
            call_id: "call_original".into(),
            agent: "build".into(),
            directory: PathBuf::from("/tmp"),
            worktree: PathBuf::from("/tmp"),
            project_id: "global".into(),
            workspace_id: None,
            global: app.global.clone(),
            cancel: CancellationToken::new(),
            stop: oc_tools::Stop::none(),
            progress: Arc::new(|_| {}),
            config: Arc::new(oc_tools::tool::ToolConfig::default()),
            host,
            codemode: false,
        };
        let job_id = "cm_recovered".to_string();
        let notification_id = "msg_recovered_notification".to_string();
        let execute: Execute = Box::new(move |_| {
            Box::pin(async move {
                let _ = release_rx.await;
                Ok(ToolResult::text("continued"))
            })
        });
        let result = run(
            app.clone(),
            job_id.clone(),
            ctx,
            Output {
                max_lines: 100,
                max_bytes: 10_000,
                data: temp.path().to_path_buf(),
            },
            execute,
            Options {
                background: true,
                notification_id: Some(notification_id.clone()),
                ..Options::default()
            },
        )
        .await
        .expect("background recovery returns the normal receipt");
        assert_eq!(result.metadata.unwrap().get("jobID"), Some(&json!(job_id)));
        let row = app
            .jobs
            .pending_background()
            .into_iter()
            .find(|row| row["id"] == job_id)
            .expect("recovered job remains pending");
        assert_eq!(row["notificationID"], notification_id);
        assert_eq!(row["recovery"]["jobID"], job_id);
        assert_eq!(row["status"], "running");
        let _ = release_tx.send(());
        let _ = app.jobs.wait("cm_recovered").await;
    }

    #[tokio::test]
    async fn cancelled_foreground_job_settles_the_call_without_waiting_for_its_result() {
        // #68387: a job stopped from inside a child agent settles cancelled while its run
        // future is still in flight (and will never send a result). The blocked call must
        // end interrupted instead of waiting on that result forever.
        let temp = tempfile::tempdir().unwrap();
        let mut global = oc_util::Global::resolve();
        global.data = temp.path().join("data");
        std::fs::create_dir_all(&global.data).unwrap();
        let db =
            oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
        let app = App::new(global, db, "test");
        let host = Arc::new(crate::host::CoreHost {
            app: app.clone(),
            skills: Arc::new(Vec::new()),
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
            mcp: None,
            location: None,
            engine: None,
            blocking_parent: None,
            opencode_api_enabled: false,
        });
        let ctx = ToolContext {
            automation_id: None,
            session_id: "ses_child_stop".into(),
            message_id: "msg_child_stop".into(),
            call_id: "call_child_stop".into(),
            agent: "build".into(),
            directory: PathBuf::from("/tmp"),
            worktree: PathBuf::from("/tmp"),
            project_id: "global".into(),
            workspace_id: None,
            global: app.global.clone(),
            cancel: CancellationToken::new(),
            stop: oc_tools::Stop::none(),
            progress: Arc::new(|_| {}),
            config: Arc::new(oc_tools::tool::ToolConfig::default()),
            host,
            codemode: false,
        };
        let job_id = "cm_child_stop".to_string();
        let execute: Execute = Box::new(move |_| Box::pin(std::future::pending::<Exit>()));
        let run_app = app.clone();
        let run_job_id = job_id.clone();
        let call = tokio::spawn(async move {
            run(
                run_app,
                run_job_id,
                ctx,
                Output {
                    max_lines: 100,
                    max_bytes: 10_000,
                    data: temp.path().to_path_buf(),
                },
                execute,
                Options {
                    background: false,
                    timeout_ms: Some(60_000),
                    ..Options::default()
                },
            )
            .await
        });
        // Let the call start and block on its job, then stop the job as a child agent would.
        while app.jobs.get(&job_id).is_none() {
            tokio::task::yield_now().await;
        }
        app.jobs.cancel(&job_id);
        let exit = tokio::time::timeout(std::time::Duration::from_secs(5), call)
            .await
            .expect("cancelled foreground call settles instead of deadlocking")
            .unwrap();
        assert_eq!(exit.unwrap_err().kind, ToolErrorKind::Interrupted);
    }

    fn bg_test_app() -> (tempfile::TempDir, Arc<App>) {
        let temp = tempfile::tempdir().unwrap();
        let mut global = oc_util::Global::resolve();
        global.data = temp.path().join("data");
        std::fs::create_dir_all(&global.data).unwrap();
        let db =
            oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
        let app = App::new(global, db, "test");
        (temp, app)
    }

    fn seed_session(app: &App, session_id: &str) {
        app.db
            .with(|c| {
                c.execute_batch(
                    "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/project', 0, 0, '[]');",
                )?;
                c.execute(
                    "INSERT OR IGNORE INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES (?1, 'global', ?1, '/project', 'test', 0, 0)",
                    rusqlite::params![session_id],
                )?;
                Ok(())
            })
            .expect("seed session");
    }

    fn bg_ctx(app: &Arc<App>, session_id: &str) -> ToolContext {
        ToolContext {
            automation_id: None,
            session_id: session_id.into(),
            message_id: format!("msg_{session_id}"),
            call_id: format!("call_{session_id}"),
            agent: "build".into(),
            directory: PathBuf::from("/tmp"),
            worktree: PathBuf::from("/tmp"),
            project_id: "global".into(),
            workspace_id: None,
            global: app.global.clone(),
            cancel: CancellationToken::new(),
            stop: oc_tools::Stop::none(),
            progress: Arc::new(|_| {}),
            config: Arc::new(oc_tools::tool::ToolConfig::default()),
            host: Arc::new(crate::host::CoreHost {
                app: app.clone(),
                skills: Arc::new(Vec::new()),
                mcp_skill_entries: Arc::new(parking_lot::RwLock::new(Default::default())),
                mcp: None,
                location: None,
                engine: None,
                blocking_parent: None,
                opencode_api_enabled: false,
            }),
            codemode: false,
        }
    }

    async fn start_pending_background(
        app: &Arc<App>,
        temp: &tempfile::TempDir,
        session_id: &str,
    ) -> String {
        seed_session(app, session_id);
        let execute: Execute = Box::new(move |_| Box::pin(std::future::pending::<Exit>()));
        let receipt = run(
            app.clone(),
            format!("cm_{session_id}"),
            bg_ctx(app, session_id),
            Output {
                max_lines: 100,
                max_bytes: 10_000,
                data: temp.path().to_path_buf(),
            },
            execute,
            Options {
                background: true,
                ..Options::default()
            },
        )
        .await
        .expect("background script starts");
        receipt
            .metadata
            .and_then(|m| m.get("jobID").cloned())
            .and_then(|v| v.as_str().map(str::to_string))
            .expect("receipt carries the job id")
    }

    fn synthetic_notices(app: &App, session_id: &str) -> Vec<crate::inbox::InboxRow> {
        crate::inbox::list(&app.bus, session_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|row| row.kind == "synthetic")
            .collect()
    }

    #[tokio::test]
    async fn caller_cancel_of_background_script_delivers_cancelled_notice() {
        let (temp, app) = bg_test_app();
        let job_id = start_pending_background(&app, &temp, "ses_bg_cancel").await;
        app.jobs.cancel(&job_id);
        // The cancelled notice is admitted and the outbox row acknowledged.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let notices = synthetic_notices(&app, "ses_bg_cancel");
            if !notices.is_empty() {
                let metadata = &notices[0].payload["metadata"];
                assert_eq!(metadata["jobID"], job_id);
                assert_eq!(metadata["state"], "cancelled");
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "cancelled notice never arrived"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            app.jobs
                .pending_background()
                .iter()
                .all(|row| row["id"] != job_id),
            "outbox row completed after delivery"
        );
    }

    #[tokio::test]
    async fn teardown_cancel_of_background_script_stays_silent() {
        let (temp, app) = bg_test_app();
        let job_id = start_pending_background(&app, &temp, "ses_bg_teardown").await;
        app.jobs.cancel_session("ses_bg_teardown");
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(
            synthetic_notices(&app, "ses_bg_teardown").is_empty(),
            "teardown cancel must not wake the session it interrupted"
        );
        assert!(app.jobs.get(&job_id).is_none());
    }
}
