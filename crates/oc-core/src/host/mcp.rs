//! MCP server, resource and tool calls the host exposes to tools.

use super::CoreHost;
use oc_tools::host::*;
use serde_json::Value;

impl CoreHost {
    pub(super) async fn mcp_servers(&self) -> Result<Vec<String>, String> {
        Ok(self
            .mcp
            .as_ref()
            .map(|m| m.servers().into_iter().map(|s| s.name).collect())
            .unwrap_or_default())
    }

    pub(super) async fn mcp_resource_catalog(&self) -> Result<Value, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        serde_json::to_value(m.resource_catalog().await).map_err(|e| e.to_string())
    }

    pub(super) async fn mcp_resources(&self, server: &str) -> Result<Value, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        let r = m.resources(server).await.map_err(|e| e.to_string())?;
        serde_json::to_value(r).map_err(|e| e.to_string())
    }

    pub(super) async fn mcp_read_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Option<Value>, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        let r = m
            .read_resource(server, uri)
            .await
            .map_err(|e| e.to_string())?;
        Ok(r.map(|r| serde_json::to_value(r).unwrap_or(Value::Null)))
    }

    pub(super) async fn mcp_call_tool(
        &self,
        server: &str,
        name: &str,
        args: Value,
        session_id: &str,
    ) -> Result<McpCallResult, McpCallError> {
        let Some(m) = &self.mcp else {
            return Err(McpCallError::Other(unsupported("MCP")));
        };
        match m
            .call_tool(server, name, Some(args), Some(session_id))
            .await
        {
            Ok(r) => Ok(McpCallResult {
                content: r
                    .content
                    .into_iter()
                    .map(|c| match c {
                        oc_mcp::types::CallToolContent::Text { text } => McpContent::Text(text),
                        oc_mcp::types::CallToolContent::Media {
                            data,
                            mime_type,
                            uri,
                        } => McpContent::Data {
                            data,
                            mime: mime_type,
                            uri,
                        },
                    })
                    .collect(),
                structured: r.structured,
                is_error: r.is_error,
            }),
            Err(oc_mcp::manager::ManagerError::NotFound(s)) => {
                Err(McpCallError::NotFound { server: s })
            }
            Err(oc_mcp::manager::ManagerError::ToolCall { message, .. }) => {
                Err(McpCallError::ToolCall { message })
            }
            Err(e) => Err(McpCallError::Other(e.to_string())),
        }
    }
}
