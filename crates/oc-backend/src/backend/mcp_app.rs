//! MCP Apps endpoints (`server/src/handlers/mcp.ts` `appResource`/`appCall`,
//! 2.5.1): an MCP App's view reads `ui://` resources and calls its own
//! server's app-visible tools, each behind the session's permissions.

use oc_server::generated::{
    ExperimentalMcpAppCallRequest, ExperimentalMcpAppResourceRequest, McpAppCallResult,
    McpResourceContent,
};
use oc_server::{ApiError, RequestContext};
use serde_json::{Map, Value, json};

use crate::engine::Engine;
use crate::util::conv;

use super::helpers::mcp_not_found;

fn refused(message: impl Into<String>) -> ApiError {
    ApiError::forbidden(message)
}

fn app_visibility(raw: &Map<String, Value>) -> Vec<String> {
    match raw
        .get("_meta")
        .and_then(|meta| meta.get("ui"))
        .and_then(|ui| ui.get("visibility"))
        .and_then(Value::as_array)
    {
        Some(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        None => vec!["model".to_string(), "app".to_string()],
    }
}

impl Engine {
    async fn require_mcp_apps(&self, ctx: &RequestContext) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        if oc_config::flag::enabled(&loc.location.entries, "mcp_apps") {
            Ok(())
        } else {
            Err(refused("MCP Apps are not enabled"))
        }
    }

    fn require_session(&self, session_id: &str) -> Result<(), ApiError> {
        self.app
            .sessions
            .get(session_id)
            .map(|_| ())
            .map_err(|_| ApiError::session_not_found(session_id.to_string()))
    }

    async fn ask_app(
        &self,
        session_id: &str,
        action: &str,
        resources: Vec<String>,
        save: Option<Vec<String>>,
        metadata: Map<String, Value>,
    ) -> Result<(), ApiError> {
        let assert = oc_core::permission::AssertInput {
            id: None,
            session_id: session_id.to_string(),
            action: action.to_string(),
            resources,
            save,
            metadata: Some(metadata),
            source: None,
            agent: None,
        };
        match self.app.permissions.assert(assert).await {
            Ok(()) => Ok(()),
            // A view acts for the user, so a denial or decline goes back to it
            // rather than ending a step as a tool call's does.
            Err(oc_core::permission::PermissionError::Declined) => {
                Err(refused("The user declined the request"))
            }
            Err(oc_core::permission::PermissionError::Corrected { feedback }) => {
                Err(refused(feedback))
            }
            Err(blocked @ oc_core::permission::PermissionError::Blocked { .. }) => {
                Err(refused(blocked.to_string()))
            }
        }
    }

    pub(super) async fn experimental_mcp_app_resource_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAppResourceRequest,
    ) -> Result<McpResourceContent, ApiError> {
        self.require_mcp_apps(ctx).await?;
        let session_id = req.body.session_id.as_str().unwrap_or_default().to_string();
        self.require_session(&session_id)?;
        let uri = req.body.uri.clone();
        if !uri.starts_with("ui://") {
            self.ask_app(
                &session_id,
                "opencode_read_mcp_resource",
                vec![format!("{}:{}", req.server, uri)],
                Some(vec![format!("{}:*", req.server)]),
                json!({ "server": req.server, "uri": uri })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            )
            .await?;
        }
        let m = self.mcp_for(ctx, &req.server).await?;
        if m.status(&req.server).is_none() {
            return Err(mcp_not_found(&req.server));
        }
        let content = m
            .read_resource(&req.server, &uri)
            .await
            .map_err(|e| refused(e.to_string()))?;
        let Some(content) = content else {
            return Err(refused(format!(
                "MCP server {:?} offers no resources",
                req.server
            )));
        };
        conv(content)
    }

    pub(super) async fn experimental_mcp_app_call_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAppCallRequest,
    ) -> Result<McpAppCallResult, ApiError> {
        self.require_mcp_apps(ctx).await?;
        let session_id = req.body.session_id.as_str().unwrap_or_default().to_string();
        self.require_session(&session_id)?;
        let name = req.body.name.as_str().unwrap_or_default().to_string();
        let args = req.body.arguments.clone().unwrap_or_default();
        let m = self.mcp_for(ctx, &req.server).await?;
        let tool = m
            .tools()
            .into_iter()
            .find(|tool| tool.server == req.server && tool.name == name);
        let Some(tool) = tool.filter(|tool| app_visibility(&tool.raw).iter().any(|v| v == "app"))
        else {
            return Err(refused(format!(
                "MCP server {:?} has no tool {:?} its app can call",
                req.server, name
            )));
        };
        let action = oc_tools::tool::effective_name(
            &tool.name,
            Some(&oc_tools::tool::normalized_name(&tool.server)),
        );
        self.ask_app(
            &session_id,
            &action,
            vec!["*".to_string()],
            Some(vec!["*".to_string()]),
            json!({ "input": args, "app": true })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
        .await?;
        let args_value = if args.is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            Value::Object(args)
        };
        match m
            .call_tool(
                &tool.server,
                &tool.name,
                Some(args_value),
                Some(&session_id),
            )
            .await
        {
            Ok(result) => Ok(McpAppCallResult {
                is_error: result.is_error,
                content: result
                    .content
                    .into_iter()
                    .map(|block| match block {
                        oc_mcp::CallToolContent::Text { text } => {
                            json!({ "type": "text", "text": text })
                                .as_object()
                                .cloned()
                                .unwrap_or_default()
                        }
                        oc_mcp::CallToolContent::Media {
                            data, mime_type, ..
                        } => json!({
                            "type": "file",
                            "uri": format!("data:{mime_type};base64,{data}"),
                            "mime": mime_type,
                        })
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    })
                    .collect(),
                structured_content: result.structured,
                meta: None,
            }),
            Err(error) => Ok(McpAppCallResult {
                is_error: true,
                content: vec![
                    json!({ "type": "text", "text": error.to_string() })
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                ],
                structured_content: None,
                meta: None,
            }),
        }
    }
}
