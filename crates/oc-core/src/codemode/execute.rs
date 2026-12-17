//! The `execute` tool's host and its execution paths (`execute`, `execute_in`, `execute_env`).

use std::sync::Arc;

use parking_lot::Mutex;

use futures::future::BoxFuture;
use oc_codemode::codemode::{CodeMode, ExecResult, ExecutionBackend};
use oc_codemode::execute_tool;
use oc_codemode::execute_tool::{ExecuteFile, ProgressRows};
use oc_codemode::host::{
    CallResult, ExtensionInvocation, Host, HostValue, Json, ToolCallError, ToolInvocation,
};
use oc_schema::{Metadata, ToolContent};
use oc_tools::registry::{ExecuteHooks, NoHooks, execute_tool as run_tool};
use oc_tools::{Snapshot, Tool, ToolContext, ToolError, ToolResult};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{Stopper, codemode_repl, qualified_name, runtime};
use crate::codemode::fetch::{
    fetch_authorize, fetch_redirect_check, opencode_api_authorize, opencode_api_fetch,
};

pub(super) struct Collected {
    pub(super) index: usize,
    pub(super) files: Vec<ExecuteFile>,
}

/// Execute progress throttling: each update replaces the last, so at most one is sent per 100 ms, and a trailing
/// one carries the latest rows (`codemode/tool.ts` `record`/`publish`).
pub(super) const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Throttle {
    pub(super) published_at: Option<tokio::time::Instant>,
    /// The pending trailing update.
    pub(super) trailing: Option<tokio::task::JoinHandle<()>>,
}

/// The host bridging programs to the registry's CodeMode tools.
/// One `(qualified name, tool name, tool)` triple of an [`ExecuteHost`].
pub(super) type ToolListItem = (String, String, Arc<dyn Tool>);

pub(super) type ToolList = Vec<ToolListItem>;

pub(super) struct ExecuteHost {
    pub(super) tools: Arc<ToolList>,
    pub(super) ctx: ToolContext,
    /// The program's calls, marked as made by the `execute` call until it ends: their permission requests show on its
    /// row (2.3.1, #64324).
    pub(super) nested: Mutex<Vec<crate::permission::Nested>>,
    /// `tool.execute.before/after` for nested calls (`beforeExecute` → `executeTool`).
    pub(super) hooks: Arc<dyn ExecuteHooks>,
    pub(super) rows: ProgressRows,
    pub(super) throttle: Mutex<Throttle>,
    pub(super) calls: Mutex<usize>,
    pub(super) files: Arc<Mutex<Vec<Collected>>>,
    /// The files the program changes, shown under the call as it runs and when it ends in the foreground. A failed
    /// or stopped one keeps them too, since they really changed (2.4.1, #65002/#65247).
    pub(super) diffs: Arc<Mutex<crate::codemode::diffs::Diffs>>,
    pub(super) stop: Stopper,
    pub(super) this: std::sync::Weak<ExecuteHost>,
}

impl ExecuteHost {
    /// Sends the current rows (the caller holds the throttle lock).
    pub(super) fn publish_locked(&self, throttle: &mut Throttle) {
        throttle.trailing = None;
        throttle.published_at = Some(tokio::time::Instant::now());
        let mut metadata = Metadata::new();
        metadata.insert(
            "toolCalls".into(),
            serde_json::to_value(self.rows.rows()).unwrap_or(Value::Array(Vec::new())),
        );
        let diffs = self.diffs.lock();
        if !diffs.is_empty() {
            metadata.insert("files".into(), diffs.to_json());
        }
        drop(diffs);
        self.ctx.progress(metadata);
    }

    /// `record`: the rows already changed; publish now, or schedule the trailing update unless one is pending.
    pub(super) fn record(&self, changed: bool) {
        if !changed {
            return;
        }
        let mut throttle = self.throttle.lock();
        if throttle.trailing.is_some() {
            return;
        }
        let now = tokio::time::Instant::now();
        let due = throttle
            .published_at
            .map(|at| at + PROGRESS_INTERVAL)
            .filter(|due| *due > now);
        let Some(due) = due else {
            return self.publish_locked(&mut throttle);
        };
        let this = self.this.clone();
        throttle.trailing = Some(tokio::spawn(async move {
            tokio::time::sleep_until(due).await;
            if let Some(host) = this.upgrade() {
                let mut throttle = host.throttle.lock();
                if throttle.trailing.is_some() {
                    host.publish_locked(&mut throttle);
                }
            }
        }));
    }

    /// A success drops the pending update, since the result carries the final rows.
    pub(super) fn drop_trailing(&self) {
        if let Some(handle) = self.throttle.lock().trailing.take() {
            handle.abort();
        }
    }

    /// The execution ends without a result: running calls settle as errors, and the pending rows are sent.
    pub(super) fn interrupt(&self) {
        self.record(self.rows.interrupt_running());
        self.flush_trailing();
    }

    /// A failed or interrupted execution keeps its last progress, so pending rows are sent before it settles.
    pub(super) fn flush_trailing(&self) {
        let mut throttle = self.throttle.lock();
        if let Some(handle) = throttle.trailing.take() {
            handle.abort();
            self.publish_locked(&mut throttle);
        }
    }
}

/// The tool a call runs after the plugin hooks: a plugin may rename a call in a Code Mode program, as it may a direct
/// call, to another of the program's tools (2.3.1, #63633).
pub(super) fn renamed(
    tools: &[(String, String, Arc<dyn Tool>)],
    name: String,
    tool: Arc<dyn Tool>,
    hooked: String,
) -> Result<(String, Arc<dyn Tool>), ToolError> {
    if hooked == name {
        return Ok((name, tool));
    }
    match tools
        .iter()
        .find(|(_, registered, _)| *registered == hooked)
    {
        Some((_, registered, tool)) => Ok((registered.clone(), tool.clone())),
        None => Err(ToolError::new(format!(
            "Tool is not available for this request: {hooked}"
        ))),
    }
}

pub(super) fn output_files(content: &[ToolContent]) -> Vec<ExecuteFile> {
    content
        .iter()
        .filter_map(|part| match part {
            ToolContent::File { uri, mime, name } => {
                execute_tool::output_file(uri, mime, name.as_deref())
            }
            _ => None,
        })
        .collect()
}

/// The program-visible value of a nested result: declared output, else the joined text (null when empty).
pub(super) fn result_value(result: &ToolResult) -> Value {
    if let Some(output) = &result.output {
        return output.clone();
    }
    let text = result.text_content();
    if text.is_empty() {
        Value::Null
    } else {
        Value::String(text)
    }
}

impl Host for ExecuteHost {
    fn call(
        &self,
        path: &str,
        input: Option<Json>,
    ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        let found: Option<ToolListItem> = self
            .tools
            .iter()
            .find(|(qualified, _, _)| qualified == path)
            .cloned();
        let index = {
            let mut calls = self.calls.lock();
            let index = *calls;
            *calls += 1;
            index
        };
        let mut ctx = self.ctx.clone();
        ctx.codemode = true;
        // Its own ID, so plugin hooks and traces can tell the program's calls apart. It has no row, so until the
        // program ends its permission requests show on the execute call's (#64324).
        ctx.call_id = oc_schema::id::ascending("call");
        self.nested
            .lock()
            .push(crate::permission::nested(&ctx.call_id, &self.ctx.call_id));
        // Progress replaces the execute call's own, so an inner tool's updates would hide the call rows (#60480).
        ctx.progress = Arc::new(|_| {});
        // A stop is the execute call's to handle: a nested call never fails it with its own error (2.3.0).
        ctx.stop = oc_tools::Stop::none();
        let files = self.files.clone();
        let diffs = self.diffs.clone();
        let this = self.this.clone();
        let hooks = self.hooks.clone();
        let stop = self.stop.clone();
        let tools = self.tools.clone();
        Box::pin(async move {
            let Some((_, name, tool)) = found else {
                return Err(ToolCallError::failure("Execute context is unavailable"));
            };
            // The program sees the same failure text the model gets for a direct call (#60109); a defect such as
            // a declined permission ends the execution instead.
            let fail = |e: ToolError| {
                if e.is_defect() {
                    let message = e.model_message();
                    stop.stop(e);
                    return ToolCallError::Failure(message);
                }
                ToolCallError::Failure(e.model_message())
            };
            let mut input = input.unwrap_or(Value::Null);
            let mut hooked = name.clone();
            hooks
                .before(&mut hooked, &mut input, &ctx)
                .await
                .map_err(fail)?;
            let (name, tool) = renamed(&tools, name, tool, hooked).map_err(fail)?;
            let called = input.clone();
            let executed = run_tool(tool.as_ref(), &name, input, ctx, hooks.as_ref())
                .await
                .map_err(fail)?;
            // The name the program called, so a namespaced tool that happens to be named edit or write records nothing.
            let changed = crate::codemode::diffs::changes(&name, &called, &executed);
            if !changed.is_empty() {
                let mut collector = diffs.lock();
                for change in changed {
                    collector.record(change);
                }
                drop(collector);
                if let Some(host) = this.upgrade() {
                    host.record(true);
                }
            }
            let collected = output_files(&executed.content);
            if !collected.is_empty() {
                files.lock().push(Collected {
                    index,
                    files: collected,
                });
            }
            Ok(Some(result_value(&executed)))
        })
    }

    fn tool_before(&self, call: &ToolInvocation) -> BoxFuture<'static, Result<(), ToolCallError>> {
        self.rows.tool_started(call);
        self.record(true);
        Box::pin(async { Ok(()) })
    }

    fn tool_after(&self, call: &ToolInvocation, result: &CallResult) {
        self.record(self.rows.settled(call.id, result).is_some());
    }

    fn extension_before(
        &self,
        call: &ExtensionInvocation,
    ) -> BoxFuture<'static, Result<(), HostValue>> {
        self.record(self.rows.extension_started(call).is_some());
        Box::pin(async { Ok(()) })
    }

    fn extension_after(&self, call: &ExtensionInvocation, result: &CallResult) {
        self.record(self.rows.settled(call.id, result).is_some());
    }
}

/// Runs the `execute` tool: `{ code }` → `{ output, content, metadata }` like upstream `CodeModeTool.create`.
pub async fn execute(
    snapshot: &Snapshot,
    input: Value,
    ctx: ToolContext,
) -> Result<ToolResult, ToolError> {
    execute_with(snapshot, input, ctx, Arc::new(NoHooks)).await
}

/// [`execute`] with plugin hooks around every nested tool call.
pub async fn execute_with(
    snapshot: &Snapshot,
    input: Value,
    ctx: ToolContext,
    hooks: Arc<dyn ExecuteHooks>,
) -> Result<ToolResult, ToolError> {
    execute_in(snapshot, input, ctx, hooks, None).await
}

/// Environment for persistent-REPL execution (leaf-1.2.2).
#[derive(Clone)]
pub struct ExecuteEnv {
    pub repl: Arc<codemode_repl::ReplService>,
    pub subagent: bool,
    /// True only when the caller is in upstream's full Code Mode bundle, whose scripts are restart-aware.
    pub full: bool,
    /// Durable background job ID; upstream `CodeModeJob.RunID` is the suspended program's resume key.
    pub job_id: Option<String>,
}

/// Runs one execute program: through the persistent REPL when armed, else
/// one-shot. Cancellation/stop handling matches the previous inline select:
/// host progress is interrupted first, then the call ends interrupted/declined.
pub(super) async fn execute_dispatch(
    runtime: &CodeMode,
    code: &str,
    ctx: &ToolContext,
    env: Option<&ExecuteEnv>,
    cancel: CancellationToken,
    stop: Stopper,
    host: &Arc<ExecuteHost>,
) -> Result<ExecResult, ToolError> {
    #[cfg(not(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )))]
    if env
        .as_ref()
        .is_some_and(|env| env.full && ctx.config.codemode_repl)
        && matches!(runtime.backend(), ExecutionBackend::Rust)
    {
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                "Code Mode REPL is using the Rust interpreter; active cells cannot resume across a planned server handoff on this build"
            );
        }
    }
    if env.as_ref().is_some_and(|env| env.full) && crate::codemode::handoff::active() {
        return Err(ToolError::new(
            "The server is restarting, so this Code Mode script was not started. Run it again after the restart.",
        ));
    }
    let repl_env = env.filter(|env| {
        env.full
            && ctx.config.codemode_repl
            && (matches!(runtime.backend(), ExecutionBackend::Rust)
                || cfg!(all(
                    feature = "bun-prototype",
                    any(target_os = "macos", target_os = "linux")
                )))
    });
    if let Some(env) = repl_env {
        let run_id = env.job_id.as_deref().unwrap_or(&ctx.call_id);
        if let Some(job_id) = env.job_id.as_deref() {
            env.repl
                .save_run_context(&ctx.session_id, job_id, &ctx.call_id, &ctx.message_id, code)
                .map_err(ToolError::new)?;
        }
        let flag = env.repl.cancel_token_of(&ctx.session_id);
        flag.store(false, std::sync::atomic::Ordering::Relaxed);
        let mode_key = codemode_repl::mode_key(ctx.config.codemode_agents);
        let session_bindings = vec![(
            "sessionID".to_string(),
            Value::String(ctx.session_id.clone()),
        )];
        let cell = env.repl.run_cell(
            &ctx.session_id,
            Some(&ctx.message_id),
            run_id,
            &mode_key,
            env.subagent,
            Some(format!(
                "{}\0{}",
                ctx.directory.to_string_lossy(),
                ctx.workspace_id.as_deref().unwrap_or("")
            )),
            Arc::new(runtime.clone()),
            code,
            &session_bindings,
            Some(cancel.clone()),
        );
        tokio::select! {
            result = cell => {
                if env.repl.has_suspended_run(&ctx.session_id, run_id) {
                    if ctx.config.codemode_agents {
                        crate::codemode::agents::suspend_call_workers(&ctx.call_id);
                    }
                    return Err(ToolError::interrupted());
                }
                if let Some(job_id) = env.job_id.as_deref() {
                    let _ = env.repl.delete_run_context(&ctx.session_id, job_id);
                }
                if let Some(defect) = stop.defect.lock().take() {
                    host.interrupt();
                    return Err(defect);
                }
                return Ok(result);
            }
            _ = cancel.cancelled() => {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                host.interrupt();
                return Err(ToolError::interrupted());
            }
            _ = stop.token.cancelled() => {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                host.interrupt();
                let defect = stop.defect.lock().take();
                return Err(defect.unwrap_or_else(ToolError::declined));
            }
        }
    }
    tokio::select! {
        result = runtime.execute(code) => Ok(result),
        _ = cancel.cancelled() => {
            host.interrupt();
            Err(ToolError::interrupted())
        }
        _ = stop.token.cancelled() => {
            host.interrupt();
            let defect = stop.defect.lock().take();
            Err(defect.unwrap_or_else(ToolError::declined))
        }
    }
}

pub async fn execute_in(
    snapshot: &Snapshot,
    input: Value,
    ctx: ToolContext,
    hooks: Arc<dyn ExecuteHooks>,
    path: Option<String>,
) -> Result<ToolResult, ToolError> {
    execute_env(snapshot, input, ctx, hooks, path, None).await
}

pub async fn execute_env(
    snapshot: &Snapshot,
    input: Value,
    ctx: ToolContext,
    hooks: Arc<dyn ExecuteHooks>,
    path: Option<String>,
    env: Option<ExecuteEnv>,
) -> Result<ToolResult, ToolError> {
    let Some(code) = input.get("code").and_then(|c| c.as_str()).map(String::from) else {
        return Err(ToolError::new(
            "The execute tool was called with invalid arguments: expected { code: string }."
                .to_string(),
        ));
    };
    let files = Arc::new(Mutex::new(Vec::new()));
    let tools = Arc::new(
        snapshot
            .direct
            .iter()
            .chain(snapshot.codemode.iter())
            .map(|(name, tool)| (qualified_name(tool.as_ref()), name.clone(), tool.clone()))
            .collect(),
    );
    let stop = Stopper::default();
    let host = Arc::new_cyclic(|this| ExecuteHost {
        tools,
        nested: Mutex::new(Vec::new()),
        ctx: ctx.clone(),
        hooks,
        rows: ProgressRows::new(),
        throttle: Mutex::new(Throttle::default()),
        calls: Mutex::new(0),
        files: files.clone(),
        diffs: Arc::new(Mutex::new(crate::codemode::diffs::Diffs::default())),
        stop: stop.clone(),
        this: this.clone(),
    });
    let opencode_authorize = Some(opencode_api_authorize(ctx.clone(), stop.clone()));
    let opencode_fetch = ctx
        .host
        .code_mode_api_enabled()
        .then(|| opencode_api_fetch(ctx.clone()));
    let bun = path.as_ref().map(|_| {
        let diffs = host.diffs.clone();
        let weak = Arc::downgrade(&host);
        let record = Arc::new(move |change| {
            diffs.lock().record(change);
            if let Some(host) = weak.upgrade() {
                host.record(true);
            }
        });
        crate::codemode::bun::extension(ctx.clone(), record)
    });
    let agents = ctx
        .config
        .codemode_agents
        .then(|| crate::codemode::agents::extension(ctx.clone()));
    let runtime = runtime(
        snapshot,
        host.clone(),
        Some((
            fetch_authorize(ctx.clone(), stop.clone()),
            fetch_redirect_check(ctx.clone()),
        )),
        path,
        opencode_authorize,
        opencode_fetch,
        bun,
        agents,
        true,
    )
    .with_bindings(vec![(
        "sessionID".to_string(),
        Value::String(ctx.session_id.clone()),
    )]);
    // Leaf-1.2.5 (G8) + Phase 9: armed REPL cells run on the Bun/psychoscript
    // backend when compiled in, so persisted snapshots are upstream-compatible.
    // Bun is mandatory in supported builds: there is no operator override
    // back to the Rust serializer (spawn_warm_handle refuses non-Bun
    // backends under the same cfg).
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    let runtime = if env.as_ref().is_some_and(|env| env.full) && ctx.config.codemode_repl {
        runtime.with_execution_backend(oc_codemode::codemode::ExecutionBackend::BunCodeMode)
    } else {
        runtime
    };
    let cancel = ctx.cancel.clone();
    // The program's calls stop showing on this call's row once it ends, however it ends.
    struct Unnest(Arc<ExecuteHost>);
    impl Drop for Unnest {
        fn drop(&mut self) {
            self.0.nested.lock().clear();
        }
    }
    let _unnest = Unnest(host.clone());
    let dispatched = execute_dispatch(
        &runtime,
        &code,
        &ctx,
        env.as_ref(),
        cancel.clone(),
        stop.clone(),
        &host,
    )
    .await;
    if ctx.config.codemode_agents {
        crate::codemode::agents::close_call_workers(&ctx.call_id).await;
    }
    let result = match dispatched {
        Ok(result) => result,
        Err(e) => return Err(e),
    };
    if let Some(defect) = stop.defect.lock().take() {
        host.interrupt();
        return Err(defect);
    }
    host.drop_trailing();
    let tool_calls = host.rows.rows();
    let mut collected = std::mem::take(&mut *files.lock());
    collected.sort_by_key(|c| c.index);
    let files: Vec<ExecuteFile> = collected.into_iter().flat_map(|c| c.files).collect();
    let value = execute_tool::output(&result, tool_calls, files);
    let mut content = vec![ToolContent::Text {
        text: value.output.clone(),
    }];
    for file in &value.files {
        content.push(ToolContent::File {
            uri: format!("data:{};base64,{}", file.mime, file.data),
            mime: file.mime.clone(),
            name: file.name.clone(),
        });
    }
    let mut metadata = Metadata::new();
    metadata.insert(
        "toolCalls".into(),
        serde_json::to_value(&value.tool_calls).unwrap_or(Value::Array(Vec::new())),
    );
    if value.error == Some(true) {
        metadata.insert("error".into(), Value::Bool(true));
    }
    let changed = host.diffs.lock().clone();
    if !changed.is_empty() {
        metadata.insert("files".into(), changed.to_json());
    }
    let output = serde_json::to_value(&value).unwrap_or(Value::Null);
    Ok(ToolResult {
        output: Some(output),
        content,
        metadata: Some(metadata),
    })
}
