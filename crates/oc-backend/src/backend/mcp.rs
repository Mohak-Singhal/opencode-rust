//! MCP server endpoints: list, resource catalog, add/remove, connect/disconnect and client attach.

use oc_server::generated::{
    ExperimentalMcpAddRequest, ExperimentalMcpConnectRequest, ExperimentalMcpDisconnectRequest,
    ExperimentalMcpRemoveRequest, McpListRequest, McpResourceCatalog, McpResourceCatalogRequest,
    McpServer,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

use super::helpers::mcp_error;
use super::unavailable;

impl Engine {
    pub(super) async fn mcp_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: McpListRequest,
    ) -> Result<Vec<McpServer>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Ok(vec![]);
        };
        m.servers().into_iter().map(conv).collect()
    }

    pub(super) async fn mcp_resource_catalog_inherent(
        &self,
        ctx: &RequestContext,
        _req: McpResourceCatalogRequest,
    ) -> Result<McpResourceCatalog, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Ok(McpResourceCatalog {
                resources: vec![],
                templates: vec![],
            });
        };
        conv(m.resource_catalog().await)
    }

    pub(super) async fn experimental_mcp_add_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAddRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Err(unavailable("mcp"));
        };
        let config: oc_mcp::ServerConfig = conv(req.body.config)?;
        m.add(&req.server, config).await;
        Ok(())
    }

    pub(super) async fn experimental_mcp_remove_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpRemoveRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.remove(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    pub(super) async fn experimental_mcp_connect_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpConnectRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.connect(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    pub(super) async fn experimental_mcp_disconnect_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpDisconnectRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.disconnect(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    pub(super) async fn experimental_mcp_client_inherent(
        &self,
        ctx: &RequestContext,
        req: oc_server::McpClientAttachRequest,
    ) -> Result<oc_server::McpClientAttachment, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Err(unavailable("mcp"));
        };
        Ok(crate::client_mcp::attach(
            m,
            req.name,
            loc.key.clone(),
            self.app.bus.subscribe(),
        ))
    }
}
