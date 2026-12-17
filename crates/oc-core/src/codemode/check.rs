//! Unattended Code Mode runs (`check`) with their restricted host.

use std::sync::Arc;

use parking_lot::Mutex;

use futures::future::BoxFuture;
use oc_codemode::codemode::{CodeMode, CompatibilityProfile, ExecutionLimits};
use oc_codemode::host::{Host, HostValue, Json, ToolCallError};
use oc_tools::registry::{ExecuteHooks, execute_tool as run_tool};
use oc_tools::{Snapshot, ToolContext, ToolError};
use serde_json::Value;

use super::{Stopper, entries, qualified_name};
use crate::codemode::execute::{ToolList, ToolListItem, renamed, result_value};
use crate::codemode::fetch::{
    fetch_authorize, fetch_redirect_check, opencode_api_authorize, opencode_api_fetch,
};

/// The host of an automation's code (`CodeModeTool.check`): nested calls get the ids `call_<messageID>_<n>`, run
/// through the plugin hooks, and see the declared output (or the joined text) like an `execute` call.
pub(super) struct CheckHost {
    pub(super) tools: Arc<ToolList>,
    pub(super) ctx: ToolContext,
    pub(super) hooks: Arc<dyn ExecuteHooks>,
    pub(super) calls: Mutex<usize>,
    /// The `Unattended` rules in effect: nested calls run on the interpreter thread, outside the caller's task.
    pub(super) unattended: Option<oc_schema::types::Ruleset>,
}

impl Host for CheckHost {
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
        ctx.call_id = format!("call_{}_{index}", ctx.message_id);
        ctx.codemode = true;
        ctx.stop = oc_tools::Stop::none();
        let hooks = self.hooks.clone();
        let unattended = self.unattended.clone();
        let tools = self.tools.clone();
        let run = async move {
            let Some((_, name, tool)) = found else {
                return Err(ToolCallError::failure("Execute context is unavailable"));
            };
            let mut input = input.unwrap_or(Value::Null);
            let mut hooked = name.clone();
            let fail = |e: ToolError| ToolCallError::Failure(e.model_message());
            hooks
                .before(&mut hooked, &mut input, &ctx)
                .await
                .map_err(fail)?;
            let (name, tool) = renamed(&tools, name, tool, hooked).map_err(fail)?;
            let executed = run_tool(tool.as_ref(), &name, input, ctx, hooks.as_ref())
                .await
                .map_err(fail)?;
            Ok(Some(result_value(&executed)))
        };
        match unattended {
            Some(rules) => Box::pin(crate::permission::unattended(rules, run)),
            None => Box::pin(run),
        }
    }
}

/// The fetch checks of an automation's program, under the `Unattended` rules in effect: the interpreter runs them
/// outside the caller's task.
pub(super) fn unattended_authorize(
    authorize: oc_codemode::web::Authorize,
    rules: Option<oc_schema::types::Ruleset>,
) -> oc_codemode::web::Authorize {
    match rules {
        None => authorize,
        Some(rules) => Arc::new(move |url: String, args: Vec<HostValue>| {
            Box::pin(crate::permission::unattended(
                rules.clone(),
                authorize(url, args),
            )) as BoxFuture<'static, Result<(), HostValue>>
        }),
    }
}

pub(super) fn unattended_redirect(
    check: oc_codemode::web::CheckRedirect,
    rules: Option<oc_schema::types::Ruleset>,
) -> oc_codemode::web::CheckRedirect {
    match rules {
        None => check,
        Some(rules) => Arc::new(move |next: String, args: Vec<HostValue>, from: String| {
            Box::pin(crate::permission::unattended(
                rules.clone(),
                check(next, args, from),
            )) as BoxFuture<'static, Result<(), HostValue>>
        }),
    }
}

/// `CodeModeTool.check`: runs one program over the snapshot's Code Mode tools alone, with no model step, binding
/// `bindings` as outer globals. Since 2.4.1 (#65236) the program has `fetch`, checked like an `execute` call's as
/// `call_<messageID>_execute`; it has no OpenCode API, so `opencode://` is unavailable.
pub async fn check(
    snapshot: &Snapshot,
    code: &str,
    bindings: Vec<(String, Value)>,
    limits: ExecutionLimits,
    ctx: ToolContext,
    hooks: Arc<dyn ExecuteHooks>,
) -> oc_codemode::codemode::ExecResult {
    let tools = Arc::new(
        snapshot
            .codemode
            .iter()
            .map(|(name, tool)| (qualified_name(tool.as_ref()), name.clone(), tool.clone()))
            .collect(),
    );
    let unattended = crate::permission::current_unattended();
    let mut execution = ctx.clone();
    execution.call_id = format!("call_{}_execute", ctx.message_id);
    let stop = Stopper::default();
    let opencode_fetch = ctx
        .host
        .code_mode_api_enabled()
        .then(|| opencode_api_fetch(execution.clone()));
    let refusal = opencode_fetch
        .is_none()
        .then(|| oc_codemode::web::OPENCODE_DISABLED.to_string());
    let fetch = oc_codemode::web::extension_api_with_api(
        Arc::new(oc_codemode::web::ReqwestClient::manual()),
        Some(unattended_authorize(
            fetch_authorize(execution.clone(), stop),
            unattended.clone(),
        )),
        Some(unattended_redirect(
            fetch_redirect_check(execution.clone()),
            unattended.clone(),
        )),
        refusal,
        Some(unattended_authorize(
            opencode_api_authorize(execution, Stopper::default()),
            unattended.clone(),
        )),
        opencode_fetch,
    );
    let agents = ctx
        .config
        .codemode_agents
        .then(|| crate::codemode::agents::extension(ctx.clone()));
    let host = Arc::new(CheckHost {
        tools,
        ctx,
        hooks,
        calls: Mutex::new(0),
        unattended,
    });
    let runtime = match CodeMode::new(
        entries(snapshot, true),
        host,
        std::iter::once(fetch).chain(agents).collect(),
        limits,
    ) {
        Ok(runtime) => runtime
            .with_compatibility_profile(CompatibilityProfile::OpenCodeV242)
            .with_bindings(bindings),
        Err(e) => {
            return oc_codemode::codemode::ExecResult::Failure {
                error: oc_codemode::interp::errors::Diagnostic::new(
                    oc_codemode::interp::errors::DiagnosticKind::ExecutionFailure,
                    e.to_string(),
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            };
        }
    };
    runtime.execute(code).await
}
