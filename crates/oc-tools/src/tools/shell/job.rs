//! The job run behind a shell command, its drop guard, and background notices.

use super::{
    BACKGROUND_INSTRUCTION, CODE_MODE_MAX_BYTES, ShellOutput, background_text, result_messages,
    wall_time_seconds,
};
use crate::host::{JobStatus, SyntheticMessage};
use crate::shell::result as shell_result;
use crate::shell::service::ShellService;
use crate::tool::{ToolContext, meta};
use oc_schema::ToolContent;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Stops the command when the job's run is dropped before it settled: cancelling the job (or interrupting the call
/// that waits for it) stops the command but keeps it, output file included (`onInterrupt` → `shell.stop`, 2.3.0).
///
/// The call holds one too, with its job once started: upstream's call is uninterruptible from spawning the command
/// to blocking on its job, and an interrupt while it blocks cancels the job (`onInterrupt` → `jobs.cancel`). Here an
/// interrupted call is dropped wherever it waits, so the stop and the cancel come from the drop; without them the
/// job would keep waiting for the command, which would run on.
pub(super) struct StopOnDrop {
    pub(super) service: Arc<ShellService>,
    pub(super) id: String,
    pub(super) armed: bool,
    pub(super) job: Option<(Arc<dyn crate::host::ToolHost>, String)>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        // A server handing its daemon over leaves the command (and its job) running for the next server, which takes
        // the call over and moves the command to the background.
        if !self.armed || self.service.handoff_prepared() {
            return;
        }
        let _ = self
            .service
            .stop(&self.id, oc_schema::message::ShellStatus::Killed);
        if let (Some((host, job)), Ok(runtime)) =
            (self.job.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move {
                let _ = host.job_cancel(&job).await;
            });
        }
    }
}

/// A shell command's job run and the structured result it settles with (`startJob`).
pub struct ShellJob {
    pub run: futures::future::BoxFuture<'static, Result<String, String>>,
    pub settled: tokio::sync::watch::Receiver<Option<ShellOutput>>,
}

/// `resolveOutput`: keep the model-facing output bounded while Code Mode receives a larger structured result.
pub(super) async fn expanded_code_mode_output(
    service: &ShellService,
    started: &oc_schema::message::ShellInfo,
    base: &shell_result::Output,
    code_mode: bool,
) -> Option<shell_result::Output> {
    if !code_mode || !base.truncated || base.timeout == Some(true) {
        return None;
    }
    let expanded = service
        .result(started, usize::MAX, CODE_MODE_MAX_BYTES)
        .await;
    expanded
        .capture
        .as_ref()
        .map(|_| shell_result::output(&expanded))
}

/// `startJob`'s run: waits for the command's result and renders it. Dropping the run before it settles (its job
/// cancelled or its registry closing) stops the command, keeping it and its output file, unless the server is
/// handing its daemon over. `timeout` is the call's final timeout, for the timed-out notice.
pub fn job(
    service: Arc<ShellService>,
    started: oc_schema::message::ShellInfo,
    max_lines: usize,
    max_bytes: usize,
    code_mode: bool,
    timeout: Option<Arc<AtomicU64>>,
) -> ShellJob {
    let (settled_tx, settled) = tokio::sync::watch::channel::<Option<ShellOutput>>(None);
    let guard = StopOnDrop {
        service: service.clone(),
        id: started.id.clone(),
        armed: true,
        job: None,
    };
    let run = async move {
        // The whole guard moves into the run, so dropping the run drops it.
        let mut guard = guard;
        let result = service.result(&started, max_lines, max_bytes).await;
        guard.armed = false;
        if result.capture.is_none() {
            return Err("Command failed".to_string());
        }
        let completed = result
            .info
            .time
            .completed
            .unwrap_or_else(crate::util::now_ms);
        let truncated = result.capture.as_ref().is_some_and(|c| c.truncated);
        let base = shell_result::output(&result);
        // Content shown to the model stays at the default cap; scripts can read up to 1 MiB structurally.
        let structured_base = expanded_code_mode_output(&service, &started, &base, code_mode).await;
        let output = ShellOutput {
            base,
            structured_base,
            wall_time_seconds: wall_time_seconds(result.info.time.started, completed),
            output_path: truncated.then(|| result.info.file.clone()),
            ..Default::default()
        };
        let text = result_messages(&output, timeout.map(|t| t.load(Ordering::SeqCst))).join("\n\n");
        let _ = settled_tx.send(Some(output));
        Ok(text)
    };
    ShellJob {
        run: Box::pin(run),
        settled,
    }
}

/// `backgroundToolResult`: the tool result of a call whose command moved to the background, narrowed to what a
/// backgrounded command reports so it can be published as is: its content and metadata.
pub fn background_tool_result(
    info: &oc_schema::message::ShellInfo,
) -> (Vec<ToolContent>, oc_schema::Metadata) {
    let mut metadata = meta(vec![
        ("shellID", json!(info.id)),
        ("status", json!("running")),
        ("truncated", json!(false)),
    ]);
    if let Some(pid) = info.pid {
        metadata.insert("pid".into(), json!(pid));
    }
    let content = [
        background_text(info, None),
        BACKGROUND_INSTRUCTION.to_string(),
    ]
    .into_iter()
    .map(|text| ToolContent::Text { text })
    .collect();
    (content, metadata)
}

/// The notice a background command's settled job leaves its session (`notify`): the job's rendered output when it
/// completed, its error, or `Cancelled`.
pub fn job_notice(
    shell_id: &str,
    job: &crate::host::JobInfo,
    command: &str,
    settled: Option<&ShellOutput>,
) -> shell_result::Notification {
    let text = match (settled, job.status) {
        (Some(_), _) => job.output.clone().unwrap_or_default(),
        (None, JobStatus::Error) => job.error.clone().unwrap_or_else(|| "Command failed".into()),
        _ => "Cancelled".into(),
    };
    shell_result::notification(
        shell_id,
        Some(&job.id),
        command,
        job.status.as_str(),
        &text,
        settled.map(|o| &o.base),
    )
}

pub(super) fn spawn_notifier(
    ctx: &ToolContext,
    job_id: String,
    shell_id: String,
    command: String,
    settled: tokio::sync::watch::Receiver<Option<ShellOutput>>,
) {
    let host = ctx.host.clone();
    let session_id = ctx.session_id.clone();
    tokio::spawn(async move {
        let Ok(Some(info)) = host.job_wait(&job_id).await else {
            return;
        };
        if info.status == JobStatus::Running {
            return;
        }
        let output = if info.status == JobStatus::Completed {
            let mut rx = settled;
            loop {
                if let Some(out) = rx.borrow().clone() {
                    break Some(out);
                }
                if rx.changed().await.is_err() {
                    break None;
                }
            }
        } else {
            None
        };
        let note = job_notice(&shell_id, &info, &command, output.as_ref());
        let _ = host
            .session_synthetic(SyntheticMessage {
                id: info.notification_id.clone(),
                session_id,
                description: command.clone(),
                text: note.text,
                metadata: note.metadata,
                unlocated: true,
            })
            .await;
        if let Some(id) = &info.notification_id {
            let _ = host.job_complete_background(id).await;
        }
    });
}
