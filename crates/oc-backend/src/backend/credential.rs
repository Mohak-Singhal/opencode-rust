//! Credential endpoints (`credential.*`).

use oc_server::generated::{
    CredentialActivateRequest, CredentialCreateRequest, CredentialEntry, CredentialListRequest,
    CredentialRemoveRequest, CredentialUpdateRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::{defect, from_json};

use super::helpers::{credential_entries, integration_error};

impl Engine {
    pub(super) async fn credential_list_inherent(
        &self,
        _ctx: &RequestContext,
        _req: CredentialListRequest,
    ) -> Result<Vec<CredentialEntry>, ApiError> {
        let items = self.credentials().all().await.map_err(defect)?;
        credential_entries(&items)
            .into_iter()
            .map(from_json)
            .collect()
    }

    pub(super) async fn credential_create_inherent(
        &self,
        _ctx: &RequestContext,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        // Credentials are global, so `integration.connect` is read from the global config location, which carries
        // managed policy, the Console document and user config.
        // Upstream does not wait for that location's plugins: one it boots announces its boot after this request's
        // credential events.
        let global = self.app.global.config.display().to_string();
        let loc = self.locations.get_activating(&global).await?;
        let created = self.credential_create_at(&loc, req).await;
        self.locations.finish_boot(&global).await;
        created
    }

    pub(super) async fn credential_update_inherent(
        &self,
        _ctx: &RequestContext,
        req: CredentialUpdateRequest,
    ) -> Result<(), ApiError> {
        let update = oc_ai::credentials::CredentialUpdate {
            label: Some(req.body.label),
            value: None,
        };
        self.credentials()
            .update(&req.credential_id, update)
            .await
            .map_err(defect)
    }

    pub(super) async fn credential_remove_inherent(
        &self,
        _ctx: &RequestContext,
        req: CredentialRemoveRequest,
    ) -> Result<(), ApiError> {
        // Removal goes through the integration registry so a sign-in method can revoke the credential remotely
        // first. Credentials are global: the registry is the global config location's. Like upstream, nothing waits
        // for that location's plugins: one it boots announces its boot after this request's credential events, and
        // a method its plugins have not registered yet does not revoke.
        let global = self.app.global.config.display().to_string();
        let loc = self.locations.get_activating(&global).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        let removed = integrations
            .remove_connection(&req.credential_id)
            .await
            .map_err(integration_error);
        self.locations.finish_boot(&global).await;
        removed
    }

    pub(super) async fn credential_activate_inherent(
        &self,
        _ctx: &RequestContext,
        req: CredentialActivateRequest,
    ) -> Result<(), ApiError> {
        self.credentials()
            .activate(&req.credential_id)
            .await
            .map_err(defect)
    }
}
