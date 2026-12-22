//! Environment secret endpoints (`server/src/handlers/env-secret.ts`,
//! 2.5.1): write-only metadata over `oc_core::env_secret`, gated by the
//! opt-in-only `env_secrets` experimental flag.

#![allow(dead_code)]

use oc_server::generated::{
    EnvSecretSummary, ExperimentalSecretListRequest, ExperimentalSecretRemoveRequest,
    ExperimentalSecretSetRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::json;

use crate::engine::Engine;
use crate::util::conv;

fn invalid(error: &oc_core::env_secret::SecretError) -> ApiError {
    let mut api = ApiError::invalid_request(error.message.clone()).with_kind("env_secret_invalid");
    if let Some(field) = &error.field {
        api = api.with_field(field.clone());
    }
    api
}

impl Engine {
    async fn require_env_secrets(&self, ctx: &RequestContext) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        if oc_config::flag::enabled(&loc.location.entries, "env_secrets") {
            Ok(())
        } else {
            Err(ApiError::forbidden(
                "Environment secrets are disabled; enable experimental.env_secrets.",
            ))
        }
    }

    pub(super) async fn experimental_secret_list_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSecretListRequest,
    ) -> Result<Vec<EnvSecretSummary>, ApiError> {
        self.require_env_secrets(ctx).await?;
        let list = oc_core::env_secret::list(
            &self.app.db,
            req.scope.as_ref().map(|s| s.as_str()),
            req.project_id.as_deref(),
        )
        .map_err(|e| ApiError::encode_failed(format!("env secret list failed: {e}")))?;
        list.iter().map(conv).collect()
    }

    pub(super) async fn experimental_secret_set_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSecretSetRequest,
    ) -> Result<EnvSecretSummary, ApiError> {
        self.require_env_secrets(ctx).await?;
        let body = &req.body;
        let (summary, previous) = oc_core::env_secret::set(
            &self.app.db,
            &body.name,
            &body.value,
            body.scope.as_str(),
            body.project_id.as_deref(),
        )
        .map_err(|e| invalid(&e))?;
        if let Some(previous) = &previous {
            self.app.record_env_secret_retired(
                &summary.scope,
                summary.project_id.as_deref(),
                &summary.name,
                previous,
            );
        }
        let mut data = json!({ "name": summary.name, "scope": summary.scope });
        if let Some(project_id) = &summary.project_id {
            data["projectID"] = json!(project_id);
        }
        self.app.bus.publish("env_secret.updated", data, None);
        conv(&summary)
    }

    pub(super) async fn experimental_secret_remove_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSecretRemoveRequest,
    ) -> Result<(), ApiError> {
        self.require_env_secrets(ctx).await?;
        let removed = oc_core::env_secret::remove(
            &self.app.db,
            &req.name,
            req.scope.as_str(),
            req.project_id.as_deref(),
        )
        .map_err(|e| invalid(&e))?;
        if let Some((scope, project_id, value)) = removed {
            self.app
                .record_env_secret_retired(&scope, project_id.as_deref(), &req.name, &value);
            let mut data = json!({ "name": req.name, "scope": scope });
            if let Some(project_id) = &project_id {
                data["projectID"] = json!(project_id);
            }
            self.app.bus.publish("env_secret.updated", data, None);
        }
        Ok(())
    }
}
