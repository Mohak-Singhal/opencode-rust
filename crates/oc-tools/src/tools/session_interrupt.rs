//! `core/src/tool/plugin/session-interrupt.ts` v2.4.6. Always available in Code Mode, independent of `full_codemode`.

use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::HashSet;

pub const NAME: &str = "interrupt";
pub const PLUGIN: &str = "opencode.tool.session-interrupt";
pub const DESCRIPTION: &str =
    "Interrupt a session, and stop its background commands and subagents too.";

pub struct SessionInterruptTool;

fn fail(target: &str, message: String) -> ToolError {
    ToolError::with_cause(
        format!("Unable to interrupt session {target}"),
        ErrorCause::Error(message),
    )
}

/// Interrupt a session and all descendants; the caller's ancestor chain is protected. Each
/// session's jobs are cancelled both before and after interrupt, exactly as in the pinned plugin.
pub async fn interrupt(ctx: &ToolContext, target: &str) -> Result<String, ToolError> {
    ctx.host
        .session_get(target)
        .await
        .map_err(|e| fail(target, e))?;
    let mut ancestor = Some(ctx.session_id.clone());
    let mut inspected = HashSet::new();
    while let Some(id) = ancestor {
        if id == target {
            return Err(ToolError::new(
                "A session can't interrupt itself or a session above it",
            ));
        }
        if !inspected.insert(id.clone()) {
            return Err(fail(target, "Session ancestor cycle".into()));
        }
        ancestor = ctx
            .host
            .session_get(&id)
            .await
            .map_err(|e| fail(target, e))?
            .parent_id;
    }

    // Iterative DFS has no async recursion or unbounded call stack. The 1000-child bound follows
    // upstream `sessions.list({ parentID: sessionID, limit: 1000 })` at each level.
    let mut remaining = vec![target.to_string()];
    let mut stopped = HashSet::new();
    while let Some(id) = remaining.pop() {
        if !stopped.insert(id.clone()) {
            continue;
        }
        ctx.host
            .session_cancel_jobs(&id)
            .await
            .map_err(|e| fail(target, e))?;
        ctx.host
            .session_interrupt(&id)
            .await
            .map_err(|e| fail(target, e))?;
        ctx.host
            .session_cancel_jobs(&id)
            .await
            .map_err(|e| fail(target, e))?;
        let mut children = ctx
            .host
            .session_children(&id, 1000)
            .await
            .map_err(|e| fail(target, e))?;
        children.reverse();
        remaining.extend(children);
    }
    Ok(format!("Interrupted session {target}."))
}

#[async_trait]
impl Tool for SessionInterruptTool {
    fn name(&self) -> &str {
        NAME
    }
    fn options(&self) -> ToolOptions {
        ToolOptions::codemode("opencode.session")
    }
    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        ToolDefinition::new("opencode_session_interrupt", DESCRIPTION, json!({
            "type": "object", "properties": {
                "sessionID": { "type": "string", "pattern": "^ses", "description": "The session to interrupt." }
            }, "required": ["sessionID"], "additionalProperties": false
        })).with_output(Some(json!({"type":"string"})))
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let target = input.get("sessionID").and_then(Value::as_str).unwrap_or("");
        let answer = interrupt(&ctx, target).await?;
        Ok(ToolResult::text(answer.clone()).with_output(json!(answer)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{SessionSummary, ToolHost};
    use crate::tool::{ToolConfig, ToolContext};
    use parking_lot::Mutex;
    use std::sync::Arc;

    #[derive(Default)]
    struct Fake {
        log: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ToolHost for Fake {
        async fn ask_permission(
            &self,
            _request: crate::host::PermissionRequest,
        ) -> Result<(), crate::host::PermissionError> {
            Ok(())
        }
        async fn session_get(&self, id: &str) -> Result<SessionSummary, String> {
            let parent = match id {
                "ses_root" => None,
                "ses_caller" => Some("ses_root"),
                "ses_child" => Some("ses_root"),
                "ses_grandchild" => Some("ses_child"),
                _ => return Err(format!("Session not found: {id}")),
            };
            Ok(SessionSummary {
                id: id.into(),
                parent_id: parent.map(str::to_owned),
                agent: None,
                model: None,
                directory: "/workspace".into(),
            })
        }
        async fn session_children(&self, id: &str, limit: usize) -> Result<Vec<String>, String> {
            assert_eq!(limit, 1000);
            Ok(match id {
                "ses_child" => vec!["ses_grandchild".into()],
                _ => vec![],
            })
        }
        async fn session_cancel_jobs(&self, id: &str) -> Result<(), String> {
            self.log.lock().push(format!("cancel:{id}"));
            Ok(())
        }
        async fn session_interrupt(&self, id: &str) -> Result<(), String> {
            self.log.lock().push(format!("interrupt:{id}"));
            Ok(())
        }
    }
    fn fake_context(host: Arc<Fake>) -> ToolContext {
        let path = std::env::temp_dir().join("opencode-rs-session-interrupt-test");
        ToolContext {
            automation_id: None,
            session_id: "ses_caller".into(),
            message_id: "msg_call".into(),
            call_id: "call_1".into(),
            agent: "build".into(),
            directory: path.clone(),
            worktree: path,
            project_id: "project".into(),
            workspace_id: None,
            global: Arc::new(oc_util::Global::resolve()),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(ToolConfig::default()),
            host,
            codemode: true,
        }
    }

    #[tokio::test]
    async fn interrupt_cancels_descendants_in_order_without_interrupting_caller_or_ancestor() {
        let host = Arc::new(Fake::default());
        let ctx = fake_context(host.clone());
        assert_eq!(
            interrupt(&ctx, "ses_child").await.unwrap(),
            "Interrupted session ses_child."
        );
        assert_eq!(
            *host.log.lock(),
            vec![
                "cancel:ses_child",
                "interrupt:ses_child",
                "cancel:ses_child",
                "cancel:ses_grandchild",
                "interrupt:ses_grandchild",
                "cancel:ses_grandchild"
            ]
        );
        host.log.lock().clear();
        assert!(interrupt(&ctx, "ses_caller").await.is_err());
        assert!(interrupt(&ctx, "ses_root").await.is_err());
        assert!(interrupt(&ctx, "ses_missing").await.is_err());
        assert!(host.log.lock().is_empty());
    }

    #[test]
    fn pinned_tool_name_schema_and_visibility() {
        let tool = SessionInterruptTool;
        let def = tool.definition(&Default::default());
        assert_eq!(def.name, "opencode_session_interrupt");
        assert_eq!(def.output_schema.unwrap()["type"], "string");
        assert_eq!(
            def.input_schema["properties"]["sessionID"]["pattern"],
            "^ses"
        );
        assert_eq!(
            tool.options().namespace.as_deref(),
            Some("opencode.session")
        );
        assert!(tool.options().codemode);
    }
}
