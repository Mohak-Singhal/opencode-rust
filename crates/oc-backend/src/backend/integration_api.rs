//! `oc_server::IntegrationBackend` for [`Engine`]: the integration, MCP, plugin, credential and form operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{ApiError, IntegrationBackend, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

#[async_trait]
impl IntegrationBackend for Engine {
    async fn plugin_list(
        &self,
        ctx: &RequestContext,
        req: PluginListRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        self.plugin_list_inherent(ctx, req).await
    }

    async fn plugin_check(
        &self,
        ctx: &RequestContext,
        req: PluginCheckRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        self.plugin_check_inherent(ctx, req).await
    }

    async fn plugin_update(
        &self,
        ctx: &RequestContext,
        req: PluginUpdateRequest,
    ) -> Result<(), ApiError> {
        self.plugin_update_inherent(ctx, req).await
    }

    async fn form_list(
        &self,
        ctx: &RequestContext,
        req: FormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        self.form_list_inherent(ctx, req).await
    }

    async fn plugin_gui(
        &self,
        ctx: &RequestContext,
        req: PluginGuiRequest,
    ) -> Result<PluginGuiBundle, ApiError> {
        self.plugin_gui_inherent(ctx, req).await
    }

    async fn integration_list(
        &self,
        ctx: &RequestContext,
        req: IntegrationListRequest,
    ) -> Result<Vec<IntegrationInfo>, ApiError> {
        self.integration_list_inherent(ctx, req).await
    }

    async fn integration_get(
        &self,
        ctx: &RequestContext,
        req: IntegrationGetRequest,
    ) -> Result<IntegrationInfo, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        conv(self.integration(&integrations, &req.integration_id).await?)
    }

    async fn experimental_integration_wellknown_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalIntegrationWellknownAddRequest,
    ) -> Result<(), ApiError> {
        self.experimental_integration_wellknown_add_inherent(ctx, req)
            .await
    }

    async fn integration_connect_key(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectKeyRequest,
    ) -> Result<(), ApiError> {
        self.integration_connect_key_inherent(ctx, req).await
    }

    async fn integration_connect_external(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectExternalRequest,
    ) -> Result<(), ApiError> {
        self.integration_connect_external_inherent(ctx, req).await
    }

    async fn integration_oauth_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthConnectRequest,
    ) -> Result<IntegrationAttemptEncoded, ApiError> {
        self.integration_oauth_connect_inherent(ctx, req).await
    }

    async fn integration_oauth_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthStatusRequest,
    ) -> Result<IntegrationAttemptStatus, ApiError> {
        self.integration_oauth_status_inherent(ctx, req).await
    }

    async fn integration_oauth_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCancelRequest,
    ) -> Result<(), ApiError> {
        self.integration_oauth_cancel_inherent(ctx, req).await
    }

    async fn integration_oauth_complete(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCompleteRequest,
    ) -> Result<(), ApiError> {
        self.integration_oauth_complete_inherent(ctx, req).await
    }

    async fn integration_command_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandConnectRequest,
    ) -> Result<IntegrationCommandAttempt, ApiError> {
        self.integration_command_connect_inherent(ctx, req).await
    }

    async fn integration_command_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandStatusRequest,
    ) -> Result<IntegrationCommandAttemptStatus, ApiError> {
        self.integration_command_status_inherent(ctx, req).await
    }

    async fn integration_command_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandCancelRequest,
    ) -> Result<(), ApiError> {
        self.integration_command_cancel_inherent(ctx, req).await
    }

    async fn mcp_list(
        &self,
        ctx: &RequestContext,
        req: McpListRequest,
    ) -> Result<Vec<McpServer>, ApiError> {
        self.mcp_list_inherent(ctx, req).await
    }

    async fn mcp_resource_catalog(
        &self,
        ctx: &RequestContext,
        req: McpResourceCatalogRequest,
    ) -> Result<McpResourceCatalog, ApiError> {
        self.mcp_resource_catalog_inherent(ctx, req).await
    }

    async fn experimental_mcp_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAddRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_add_inherent(ctx, req).await
    }

    async fn experimental_mcp_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpRemoveRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_remove_inherent(ctx, req).await
    }

    async fn experimental_mcp_connect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpConnectRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_connect_inherent(ctx, req).await
    }

    async fn experimental_mcp_disconnect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpDisconnectRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_disconnect_inherent(ctx, req).await
    }

    async fn experimental_mcp_client(
        &self,
        ctx: &RequestContext,
        req: oc_server::McpClientAttachRequest,
    ) -> Result<oc_server::McpClientAttachment, ApiError> {
        self.experimental_mcp_client_inherent(ctx, req).await
    }

    async fn experimental_mcp_app_resource(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAppResourceRequest,
    ) -> Result<McpResourceContent, ApiError> {
        self.experimental_mcp_app_resource_inherent(ctx, req).await
    }

    async fn experimental_mcp_app_call(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAppCallRequest,
    ) -> Result<McpAppCallResult, ApiError> {
        self.experimental_mcp_app_call_inherent(ctx, req).await
    }

    async fn credential_list(
        &self,
        ctx: &RequestContext,
        req: CredentialListRequest,
    ) -> Result<Vec<CredentialEntry>, ApiError> {
        self.credential_list_inherent(ctx, req).await
    }

    async fn credential_create(
        &self,
        ctx: &RequestContext,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        self.credential_create_inherent(ctx, req).await
    }

    async fn credential_update(
        &self,
        ctx: &RequestContext,
        req: CredentialUpdateRequest,
    ) -> Result<(), ApiError> {
        self.credential_update_inherent(ctx, req).await
    }

    async fn credential_remove(
        &self,
        ctx: &RequestContext,
        req: CredentialRemoveRequest,
    ) -> Result<(), ApiError> {
        self.credential_remove_inherent(ctx, req).await
    }

    async fn credential_activate(
        &self,
        ctx: &RequestContext,
        req: CredentialActivateRequest,
    ) -> Result<(), ApiError> {
        self.credential_activate_inherent(ctx, req).await
    }
}
