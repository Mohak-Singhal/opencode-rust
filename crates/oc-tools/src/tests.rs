//! End-to-end tool tests with a mock host.
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use oc_schema::{Effect, PermissionRule, ToolContent};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::formatter::Formatter;
use crate::host::{FormRequest, FormResponse, PermissionError, PermissionRequest, ToolHost};
use crate::registry::{NoHooks, Registry};
use crate::tool::{
    DefinitionContext, Tool, ToolConfig, ToolContext, ToolError, ToolErrorKind, ToolResult,
};
use crate::tools;

mod more;
mod more2;
mod more3;
mod more4;
#[derive(Default)]
struct MockHost {
    requests: Mutex<Vec<PermissionRequest>>,
    deny: Mutex<Option<PermissionError>>,
    form: Mutex<Option<FormResponse>>,
    /// `(type, model)` of every enabled model.
    models: Mutex<Vec<(&'static str, crate::host::ModelSummary)>>,
    skills: Mutex<Vec<crate::host::SkillInfo>>,
    /// A resource whose requests are denied.
    denied_resource: Mutex<Option<String>>,
    /// Whether `permission_allows` answers true (for resources other than the denied one).
    allows: Mutex<bool>,
    /// The jobs cancelled, in order.
    cancelled_jobs: Mutex<Vec<String>>,
    /// The timeout of every shell command, as `shell.create.before` sees it.
    shell_timeouts: Mutex<Vec<u64>>,
    /// The agent's and session's configured rules.
    rules: Mutex<Vec<PermissionRule>>,
}

#[async_trait]
impl ToolHost for MockHost {
    async fn get_skill(&self, id: &str) -> Result<Option<crate::host::SkillInfo>, String> {
        Ok(self.skills.lock().iter().find(|s| s.id == id).cloned())
    }

    async fn permission_rules(&self, _session_id: &str, _agent: &str) -> Vec<PermissionRule> {
        self.rules.lock().clone()
    }

    async fn permission_allows(&self, request: PermissionRequest) -> bool {
        let denied = self.denied_resource.lock().clone();
        *self.allows.lock() && !request.resources.iter().any(|r| Some(r) == denied.as_ref())
    }

    async fn shell_create_before(
        &self,
        invocation: &mut crate::host::ShellInvocation,
    ) -> Result<(), String> {
        self.shell_timeouts.lock().push(invocation.timeout);
        Ok(())
    }

    async fn job_cancel(&self, id: &str) -> Result<(), String> {
        self.cancelled_jobs.lock().push(id.to_string());
        Ok(())
    }

    async fn job_background(&self, id: &str) -> Result<Option<crate::host::JobInfo>, String> {
        Ok(Some(crate::host::JobInfo {
            id: id.to_string(),
            kind: "shell".into(),
            title: None,
            status: crate::host::JobStatus::Running,
            started_at: 0,
            completed_at: None,
            output: None,
            error: None,
            notification_id: None,
        }))
    }

    async fn models_available(&self) -> Result<Vec<crate::host::ModelSummary>, String> {
        self.models_list(&[]).await
    }

    async fn models_list(
        &self,
        types: &[String],
    ) -> Result<Vec<crate::host::ModelSummary>, String> {
        let types: Vec<&str> = if types.is_empty() {
            vec!["chat"]
        } else {
            types.iter().map(String::as_str).collect()
        };
        Ok(types
            .into_iter()
            .flat_map(|kind| {
                self.models
                    .lock()
                    .iter()
                    .filter(|(t, _)| *t == kind)
                    .map(|(_, m)| m.clone())
                    .collect::<Vec<_>>()
            })
            .collect())
    }

    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        let denied = self.denied_resource.lock().clone();
        if request.resources.iter().any(|r| Some(r) == denied.as_ref()) {
            let message = format!("Permission denied: {}", request.action);
            self.requests.lock().push(request);
            return Err(PermissionError::Blocked { message });
        }
        self.requests.lock().push(request);
        match self.deny.lock().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn ask_form(&self, _request: FormRequest) -> Result<FormResponse, String> {
        Ok(self
            .form
            .lock()
            .clone()
            .unwrap_or(FormResponse::Cancelled { message: None }))
    }
}

fn context(dir: &Path, host: Arc<MockHost>) -> ToolContext {
    let mut global = oc_util::Global::resolve();
    global.data = dir.join(".data");
    global.bin = dir.join(".bin");
    global.home = dir.join(".home");
    ToolContext {
        codemode: false,
        automation_id: None,
        session_id: "ses_test".into(),
        message_id: "msg_test".into(),
        call_id: "call_1".into(),
        agent: "build".into(),
        directory: dir.to_path_buf(),
        worktree: dir.to_path_buf(),
        project_id: "prj".into(),
        workspace_id: None,
        global: Arc::new(global),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(ToolConfig::default()),
        host,
    }
}

async fn run(tool: &dyn Tool, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
    crate::registry::execute_tool(tool, tool.name(), input, ctx, &NoHooks).await
}

fn text(result: &ToolResult) -> String {
    result.text_content()
}

fn edit_ctx() -> (
    tempfile::TempDir,
    Arc<MockHost>,
    ToolContext,
    tools::edit::EditTool,
) {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MockHost::default());
    let ctx = context(dir.path(), host.clone());
    (
        dir,
        host,
        ctx,
        tools::edit::EditTool::new(Arc::new(Formatter::new())),
    )
}

/// "// José" in Latin-1, far from the edited line.
fn latin1_source() -> Vec<u8> {
    [b"// Jos\xe9\n".as_slice(), b"int MAX = 10;\n"].concat()
}

struct NullStore;

#[async_trait]
impl crate::websearch::WebSearchStore for NullStore {
    async fn kv_get(&self, _key: &str) -> Option<Value> {
        None
    }
    async fn kv_set(&self, _key: &str, _value: Value) {}
    async fn kv_remove(&self, _key: &str) {}
    async fn api_key(&self, _integration_id: &str) -> Option<String> {
        None
    }
}
