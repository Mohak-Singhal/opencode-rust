//! Requests: reading resources, getting prompts and calling tools.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::error::McpError;
use crate::protocol::{ElicitationHandler, RequestOptions};
use crate::types::{CallToolResult, to_call_tool_result};

use super::{Connection, HEADER_MISMATCH};

impl Connection {
    pub(super) async fn request(
        &self,
        what: &str,
        method: &str,
        params: Value,
        progress: bool,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Value, McpError> {
        let options = RequestOptions {
            timeout: Some(self.execution),
            progress,
            elicitation,
            ..Default::default()
        };
        let result = if method == "tools/call" {
            let result = self.client.call_tool(params.clone(), &options).await;
            match result {
                // A modern server rejects headers mirrored from a stale definition before running the tool, so
                // relist and retry once with the fresh definition.
                Err(McpError::Protocol {
                    code: HEADER_MISMATCH,
                    ..
                }) if self.modern() => match self.tools().await {
                    Ok(_) => self.client.call_tool(params, &options).await,
                    Err(error) => Err(error),
                },
                other => other,
            }
        } else {
            self.client.request(method, Some(params), &options).await
        };
        let result = result.map_err(|e| self.failure(e));
        if let Err(error) = &result {
            tracing::warn!(server = %self.server, error = %error, "failed to {what}");
        }
        result
    }

    /// `readResource`: `Ok(None)` when the server does not advertise resources.
    pub async fn read_resource(&self, uri: &str) -> Result<Option<Value>, McpError> {
        self.read_resource_for(uri, None).await
    }

    /// `readResource` whose elicitations go to `elicitation` (`PerRequest`).
    pub async fn read_resource_for(
        &self,
        uri: &str,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Option<Value>, McpError> {
        if !self.client.has_resources() {
            return Ok(None);
        }
        super::handshake::retrying(&self.server, "read MCP resource", None, || {
            self.request(
                "read MCP resource",
                "resources/read",
                json!({"uri": uri}),
                false,
                elicitation.clone(),
            )
        })
        .await
        .map(Some)
    }

    /// `prompts/get` with `arguments: args ?? {}`.
    pub async fn prompt(
        &self,
        name: &str,
        args: Option<&IndexMap<String, String>>,
    ) -> Result<Value, McpError> {
        self.prompt_for(name, args, None).await
    }

    /// `prompts/get` whose elicitations go to `elicitation` (`PerRequest`).
    pub async fn prompt_for(
        &self,
        name: &str,
        args: Option<&IndexMap<String, String>>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Value, McpError> {
        let arguments =
            serde_json::to_value(args.cloned().unwrap_or_default()).unwrap_or(json!({}));
        self.request(
            "get MCP prompt",
            "prompts/get",
            json!({"name": name, "arguments": arguments}),
            false,
            elicitation,
        )
        .await
    }

    /// `tools/call` with `arguments: args ?? {}` and `_meta["ai.opencode/sessionID"]` when known.
    pub async fn call_tool(
        &self,
        name: &str,
        args: Option<Value>,
        session_id: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        self.call_tool_for(name, args, session_id, None).await
    }

    /// `tools/call` whose elicitations go to `elicitation` (`PerRequest`).
    pub async fn call_tool_for(
        &self,
        name: &str,
        args: Option<Value>,
        session_id: Option<&str>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<CallToolResult, McpError> {
        let mut params = json!({"name": name, "arguments": args.unwrap_or_else(|| json!({}))});
        if let Some(session_id) = session_id {
            params["_meta"] = json!({"ai.opencode/sessionID": session_id});
        }
        // Requesting progress keeps long calls alive; execution is the hard wall.
        let result = self
            .request("call MCP tool", "tools/call", params, true, elicitation)
            .await?;
        Ok(to_call_tool_result(&result))
    }
}
