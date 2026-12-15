//! Execute hooks for tool calls: core permission/plan checks and misplaced-call notes.

use async_trait::async_trait;
use oc_tools::Snapshot;
use oc_tools::tool::{ToolContext, ToolErrorKind};
use std::collections::HashMap;
use std::sync::Arc;

/// `tool.execute.before/after`: the native internal hooks in their upstream order (input repair and
/// the tools' own rewrites before, the plan agent after), then the plugin callbacks.
pub(super) struct CoreHooks {
    /// The request's tools: the repair schemas and the tool-owned `execute.before` rewrites
    /// ([`oc_tools::Tool::prepare_input`], e.g. subagent's).
    pub(in super::super) snapshot: Snapshot,
    /// `opencode.tool.input.repair` (the first internal plugin) runs: the location did not remove it.
    pub(in super::super) repair: bool,
    pub(in super::super) plan: Option<PlanHooks>,
    pub(in super::super) plugins: Arc<crate::plugins::Plugins>,
    pub(in super::super) key: String,
    /// The repair plugin's notes for calls that ran under another tool or inside Code Mode, by call id.
    pub(in super::super) notes: parking_lot::Mutex<HashMap<String, Misplaced>>,
    /// Top-level calls that ran as Code Mode calls.
    pub(in super::super) in_program: parking_lot::Mutex<std::collections::HashSet<String>>,
}

/// A top-level call to a name that is not one of the request's direct tools but resolves to a registered tool
/// (`plugin/tool-input-repair.ts` `notes`, 2.4.1 #65494): another harness's name for it, or a Code Mode tool's path
/// or registry ID.
pub(super) struct Misplaced {
    /// The name the model called.
    pub(in super::super) called: String,
    /// The registered tool's ID.
    pub(in super::super) tool: String,
    /// The expression a program calls the tool by.
    pub(in super::super) expression: String,
    pub(in super::super) aliased: bool,
}

impl Misplaced {
    /// The `<tool-repair>` note, or `None` for a call to a tool's own name that ran as a direct call.
    fn note(&self, in_program: bool) -> Option<String> {
        let text = if !in_program {
            if !self.aliased {
                return None;
            }
            format!(
                "There is no \"{}\" tool, so this ran as \"{}\". Call \"{}\" next time.",
                self.called, self.tool, self.tool
            )
        } else if self.aliased {
            format!(
                "There is no \"{}\" tool, so this ran inside execute as {}(input). Call it there next time.",
                self.called, self.expression
            )
        } else {
            format!(
                "{} is a Code Mode tool, so this ran inside execute as {}(input). Call it there next time.",
                self.called, self.expression
            )
        };
        Some(format!("<tool-repair>\n{text}\n</tool-repair>"))
    }
}

impl CoreHooks {
    /// The `info` the `tool.execute.*` hooks get (2.4.1): the registration of the tool `name` runs as, a direct tool
    /// for a top-level call or a Code Mode tool for a program's, or the `execute` tool's; none for an unknown name.
    pub(super) fn info(&self, name: &str) -> Option<serde_json::Value> {
        if name == oc_codemode::execute_tool::NAME {
            let tool = crate::codemode::ExecuteTool::new(
                self.snapshot.clone(),
                Arc::new(oc_tools::registry::NoHooks),
                false,
            );
            return Some(crate::plugins::tool_json(name, &tool));
        }
        let tool = self
            .snapshot
            .direct_tool(name)
            .or_else(|| self.snapshot.codemode_tool(name))?;
        Some(crate::plugins::tool_json(name, tool.as_ref()))
    }

    /// What the repair plugin's `execute.before` notes for a top-level call to `name`: the registered tool it is
    /// another harness's name for, or the registered tool with that ID or Code Mode path.
    pub(super) fn misplaced(&self, name: &str) -> Option<Misplaced> {
        if !self.repair
            || name == oc_codemode::execute_tool::NAME
            || self.snapshot.direct_tool(name).is_some()
        {
            return None;
        }
        let aliased = self.snapshot.alias(name);
        let (id, tool) = self
            .snapshot
            .registered
            .iter()
            .find(|(id, tool)| match aliased {
                Some(target) => id == target,
                None => id == name || crate::codemode::qualified_name(tool.as_ref()) == name,
            })?;
        Some(Misplaced {
            called: name.to_string(),
            tool: id.clone(),
            expression: oc_codemode::tool_runtime::tool_expression(
                &crate::codemode::qualified_name(tool.as_ref()),
            ),
            aliased: aliased.is_some(),
        })
    }
}

#[async_trait]
impl oc_tools::registry::ExecuteHooks for CoreHooks {
    async fn before(
        &self,
        tool: &mut String,
        input: &mut serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<(), oc_tools::ToolError> {
        if self.repair {
            if let Some(target) = self.snapshot.alias(tool) {
                *tool = target.to_string();
            }
            self.snapshot.repair_input(tool, input);
        }
        if let Some(found) = self.snapshot.direct_tool(tool) {
            *input = found.prepare_input(std::mem::take(input));
        }
        if !self
            .plugins
            .has_hook(&self.key, "tool.execute.before", None)
        {
            return Ok(());
        }
        let mut event = serde_json::json!({ "tool": tool });
        if let Some(info) = self.info(tool) {
            event["info"] = info;
        }
        event["codemode"] = ctx.codemode.into();
        for (key, value) in [
            ("sessionID", &ctx.session_id),
            ("agent", &ctx.agent),
            ("messageID", &ctx.message_id),
            ("id", &ctx.call_id),
        ] {
            event[key] = value.clone().into();
        }
        event["input"] = input.clone();
        match self
            .plugins
            .trigger(&self.key, "tool.execute.before", event)
            .await
        {
            Ok(out) => {
                if let Some(t) = out.get("tool").and_then(|t| t.as_str()) {
                    *tool = t.to_string();
                }
                *input = out.get("input").cloned().unwrap_or(serde_json::Value::Null);
                Ok(())
            }
            Err(oc_plugin::HookError::Tool {
                message,
                metadata,
                cause,
            }) => {
                let mut e = crate::plugins::with_cause(
                    oc_tools::ToolError::new(message),
                    cause.map(|c| *c),
                );
                if let Some(m) = metadata.and_then(|m| m.as_object().cloned()) {
                    e = e.with_metadata(m.into_iter().collect());
                }
                Err(e)
            }
            Err(oc_plugin::HookError::Declined(decline)) => {
                Err(crate::plugins::declined_tool_error(decline))
            }
            Err(oc_plugin::HookError::Failed(message)) => Err(oc_tools::ToolError::new(message)),
        }
    }

    async fn after(
        &self,
        tool: &str,
        input: &serde_json::Value,
        result: &mut Result<oc_tools::ToolResult, oc_tools::ToolError>,
        ctx: &ToolContext,
    ) {
        // The repair plugin is the first internal plugin: tell the model how to call a misplaced call's tool next
        // time. First, so the note survives when a long result is cut at the tool output limit.
        let misplaced = self.notes.lock().remove(&ctx.call_id);
        let in_program = self.in_program.lock().remove(&ctx.call_id);
        if let Some(note) = misplaced.and_then(|m| m.note(in_program)) {
            match result {
                Ok(r) => {
                    let mut content = vec![oc_schema::ToolContent::Text { text: note }];
                    content.extend(oc_tools::registry::normalize_content(
                        std::mem::take(&mut r.content),
                        r.output.as_ref(),
                    ));
                    r.content = content;
                }
                Err(e) if e.kind == ToolErrorKind::Failure => {
                    e.message = format!("{note}\n\n{}", e.message)
                }
                Err(_) => {}
            }
        }
        // Env-secret scrubbing (`tool.execute.after` env-secret plugin):
        // values in the result or a failure message never reach the model,
        // the plan agent, or plugin hooks.
        let _ = ctx.host.scrub_env_secrets(&ctx.project_id, result).await;
        if let Some(plan) = &self.plan {
            plan.after(tool, input, result, ctx).await;
        }
        // The OpenCode Console plugin watches what a finished shell command started.
        if tool == "shell"
            && let Ok(r) = result
        {
            crate::console_watches::shell_completed(
                &self.key,
                &ctx.session_id,
                input,
                r.output.as_ref(),
            );
        }
        if !self.plugins.has_hook(&self.key, "tool.execute.after", None) {
            return;
        }
        let mut event = serde_json::json!({ "tool": tool });
        if let Some(info) = self.info(tool) {
            event["info"] = info;
        }
        event["codemode"] = ctx.codemode.into();
        for (key, value) in [
            ("sessionID", &ctx.session_id),
            ("agent", &ctx.agent),
            ("messageID", &ctx.message_id),
            ("id", &ctx.call_id),
        ] {
            event[key] = value.clone().into();
        }
        event["input"] = input.clone();
        match result {
            Ok(r) => {
                let mut v = serde_json::Map::new();
                if let Some(o) = &r.output {
                    v.insert("output".into(), o.clone());
                }
                v.insert(
                    "content".into(),
                    serde_json::to_value(&r.content).unwrap_or_default(),
                );
                if let Some(m) = &r.metadata {
                    v.insert(
                        "metadata".into(),
                        serde_json::Value::Object(m.clone().into_iter().collect()),
                    );
                }
                event["status"] = "completed".into();
                event["result"] = serde_json::Value::Object(v);
            }
            Err(e) if e.kind == ToolErrorKind::Failure => {
                let mut v = serde_json::json!({ "message": e.message });
                if let Some(m) = &e.metadata {
                    v["metadata"] = serde_json::Value::Object(m.clone().into_iter().collect());
                }
                event["status"] = "error".into();
                event["error"] = v;
            }
            // Declines, interrupts and defects are not `Tool.Error`s: no hook.
            Err(_) => return,
        }
        let out = match self
            .plugins
            .trigger(&self.key, "tool.execute.after", event.clone())
            .await
        {
            Ok(out) => out,
            Err(error) => {
                *result = Err(oc_tools::ToolError::new(error.to_string()));
                return;
            }
        };
        match result {
            Ok(r) => {
                if out.get("result") == event.get("result") {
                    return;
                }
                let next = out.get("result").cloned().unwrap_or_default();
                r.output = next.get("output").cloned();
                r.content = next
                    .get("content")
                    .cloned()
                    .and_then(|c| serde_json::from_value(c).ok())
                    .unwrap_or_default();
                r.metadata = next
                    .get("metadata")
                    .and_then(|m| m.as_object())
                    .map(|m| m.clone().into_iter().collect());
            }
            Err(e) => {
                if out.get("error") == event.get("error") {
                    return;
                }
                let next = out.get("error").cloned().unwrap_or_default();
                let mut error = oc_tools::ToolError::new(
                    next.get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or_default(),
                );
                if let Some(m) = next.get("metadata").and_then(|m| m.as_object()) {
                    error = error.with_metadata(m.clone().into_iter().collect());
                }
                *e = error;
            }
        }
    }
}

/// `tool.execute.after` for the plan agent (`plugin/plan.ts`).
pub(super) struct PlanHooks {
    pub(in super::super) dir: String,
}

#[async_trait]
impl oc_tools::registry::ExecuteHooks for PlanHooks {
    async fn after(
        &self,
        tool: &str,
        _input: &serde_json::Value,
        result: &mut Result<oc_tools::ToolResult, oc_tools::ToolError>,
        _ctx: &ToolContext,
    ) {
        if !matches!(tool, "edit" | "write" | "patch") {
            return;
        }
        if let Err(e) = result {
            let blocked = matches!(&e.cause, Some(oc_tools::tool::ErrorCause::PermissionRejected(m)) if m.starts_with("Permission denied:"));
            if blocked {
                *e = oc_tools::ToolError::new(format!(
                    "Cannot use {tool} to modify files outside the Plan directory: {}",
                    self.dir
                ));
            }
        }
    }
}
