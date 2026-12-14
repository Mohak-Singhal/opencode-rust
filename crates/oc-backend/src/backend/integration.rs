//! Integration endpoints: listing, key/external connects, OAuth and command connect flows.

use oc_server::generated::{
    ExperimentalIntegrationWellknownAddRequest, IntegrationAttemptEncoded,
    IntegrationAttemptStatus, IntegrationCommandAttempt, IntegrationCommandAttemptStatus,
    IntegrationCommandCancelRequest, IntegrationCommandConnectRequest,
    IntegrationCommandStatusRequest, IntegrationConnectExternalRequest,
    IntegrationConnectKeyRequest, IntegrationInfo, IntegrationListRequest,
    IntegrationOauthCancelRequest, IntegrationOauthCompleteRequest, IntegrationOauthConnectRequest,
    IntegrationOauthStatusRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

use super::helpers::{
    attempt_not_found, authorization_error, integration_error, is_mcp_integration,
};

impl Engine {
    pub(super) async fn integration_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: IntegrationListRequest,
    ) -> Result<Vec<IntegrationInfo>, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        // `integration.connect` decides which integrations are listed; MCP logins are never filtered.
        let statements = self.statements(&ctx.location.directory).await?;
        let list = integrations.list().await.map_err(integration_error)?;
        list.iter()
            .filter(|i| {
                is_mcp_integration(i)
                    || oc_config::policy::connect_denial(&statements, &i.id).is_none()
            })
            .map(conv)
            .collect()
    }

    pub(super) async fn experimental_integration_wellknown_add_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalIntegrationWellknownAddRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Well-known sources are integrations keyed by their origin as entered.
        let id = req.body.url.trim_end_matches('/');
        self.require_connectable(
            &loc.key,
            &self.models().integrations_for(Some(&loc.key)),
            id,
        )
        .await?;
        let entry =
            self.wellknown.add(&req.body.url).await.map_err(|e| {
                ApiError::invalid_request(e.message).with_kind("well_known_discovery")
            })?;
        // `Integration.reload()`: register the new source's login method.
        oc_ai::credentials::wellknown::register(
            &self.models().integrations_for(Some(&loc.key)),
            &[entry],
        );
        Ok(())
    }

    pub(super) async fn integration_connect_key_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectKeyRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        self.integration(&integrations, &req.integration_id).await?;
        let answer = req.body.answer.map(conv).transpose()?;
        integrations
            .connect_key(&req.integration_id, &req.body.key, answer, req.body.label)
            .await
            .map_err(authorization_error)
    }

    pub(super) async fn integration_connect_external_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectExternalRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        self.integration(&integrations, &req.integration_id).await?;
        let answer = req.body.answer.map(conv).transpose()?;
        integrations
            .connect_external(
                &req.integration_id,
                &req.body.method_id,
                answer,
                req.body.label,
            )
            .await
            .map_err(authorization_error)
    }

    pub(super) async fn integration_oauth_connect_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthConnectRequest,
    ) -> Result<IntegrationAttemptEncoded, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        let input = oc_ai::credentials::integration::OAuthConnect {
            integration_id: req.integration_id,
            method_id: req.body.method_id,
            answer: req.body.answer.map(conv).transpose()?,
            label: req.body.label,
        };
        let attempt = integrations
            .connect_oauth(input)
            .await
            .map_err(authorization_error)?;
        conv(attempt)
    }

    pub(super) async fn integration_oauth_status_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthStatusRequest,
    ) -> Result<IntegrationAttemptStatus, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        match integrations.oauth_status(&req.integration_id, &req.attempt_id) {
            Ok(s) => conv(s),
            Err(_) => Err(attempt_not_found(
                &req.integration_id,
                &req.attempt_id,
                "OAuth",
            )),
        }
    }

    pub(super) async fn integration_oauth_cancel_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCancelRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.models()
            .integrations_for(Some(&loc.key))
            .cancel_oauth(&req.integration_id, &req.attempt_id);
        Ok(())
    }

    pub(super) async fn integration_oauth_complete_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCompleteRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        integrations
            .complete_oauth(&req.integration_id, &req.attempt_id, req.body.code)
            .await
            .map_err(|e| match e {
                oc_ai::credentials::integration::IntegrationError::AttemptNotFound {
                    integration_id,
                    attempt_id,
                } => attempt_not_found(&integration_id, &attempt_id, "OAuth"),
                oc_ai::credentials::integration::IntegrationError::CodeRequired { .. } => {
                    ApiError::invalid_request("Authorization code is required")
                        .with_kind("integration_code_required")
                }
                // A failure shows its cause's message, such as a rejected pasted redirect URL.
                other => authorization_error(other),
            })
    }

    pub(super) async fn integration_command_connect_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandConnectRequest,
    ) -> Result<IntegrationCommandAttempt, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        let info = self.integration(&integrations, &req.integration_id).await?;
        let has = info
            .methods
            .iter()
            .any(|m| m.kind() == "command" && m.id() == Some(req.body.method_id.as_str()));
        if !has {
            return Err(ApiError::integration_method_not_found(
                &req.integration_id,
                &req.body.method_id,
            ));
        }
        // The location's registry: it holds the wellknown login methods and answers the status polls.
        let attempt = integrations
            .connect_command(&req.integration_id, &req.body.method_id, req.body.label)
            .await
            .map_err(authorization_error)?;
        conv(attempt)
    }

    pub(super) async fn integration_command_status_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandStatusRequest,
    ) -> Result<IntegrationCommandAttemptStatus, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        match integrations.command_status(&req.integration_id, &req.attempt_id) {
            Ok(s) => conv(s),
            Err(_) => Err(attempt_not_found(
                &req.integration_id,
                &req.attempt_id,
                "Command",
            )),
        }
    }

    pub(super) async fn integration_command_cancel_inherent(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandCancelRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.models()
            .integrations_for(Some(&loc.key))
            .cancel_command(&req.integration_id, &req.attempt_id);
        Ok(())
    }
}
