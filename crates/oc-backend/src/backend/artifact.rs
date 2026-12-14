//! Artifact endpoints (`server/src/handlers/artifact.ts`, `experimental.artifacts`).

use oc_server::generated::{
    ArtifactContent, ArtifactInfo, ArtifactProvider, ExperimentalArtifactsCreateRequest,
    ExperimentalArtifactsDeleteRequest, ExperimentalArtifactsGetRequest,
    ExperimentalArtifactsListRequest, ExperimentalArtifactsProvidersRequest,
    ExperimentalArtifactsUpdateRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::{conv, from_json};

use super::helpers::artifact_error;

impl Engine {
    pub(super) async fn experimental_artifacts_providers_inherent(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalArtifactsProvidersRequest,
    ) -> Result<Vec<ArtifactProvider>, ApiError> {
        let loc = self.artifact_location(ctx, None, None).await?;
        let list = oc_core::artifact::Service::new(&self.app, &loc.location)
            .providers()
            .await
            .map_err(artifact_error)?;
        list.into_iter().map(from_json).collect()
    }

    pub(super) async fn experimental_artifacts_list_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsListRequest,
    ) -> Result<Vec<ArtifactInfo>, ApiError> {
        let loc = self
            .artifact_location(ctx, req.session_id.as_deref(), None)
            .await?;
        let provider = req
            .provider
            .as_deref()
            .map(|p| oc_tools::util::js::trim(p).to_string());
        let list = oc_core::artifact::Service::new(&self.app, &loc.location)
            .list(req.session_id.as_deref(), provider.as_deref())
            .map_err(artifact_error)?;
        list.iter().map(conv).collect()
    }

    pub(super) async fn experimental_artifacts_create_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsCreateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        let loc = self
            .artifact_location(ctx, req.body.session_id.as_deref(), None)
            .await?;
        let body = req.body;
        let input = oc_core::artifact::CreateInput {
            title: body.title,
            files: oc_core::artifact::js_entries(body.files)
                .into_iter()
                .map(|(k, v)| (k, v.into_bytes()))
                .collect(),
            entry: body.entry,
            provider: body
                .provider
                .map(|p| oc_tools::util::js::trim(&p).to_string()),
            visibility: body.visibility.map(|v| v.as_str().to_string()),
            session_id: body.session_id,
        };
        let info = oc_core::artifact::Service::new(&self.app, &loc.location)
            .create(input)
            .await
            .map_err(artifact_error)?;
        conv(&info)
    }

    pub(super) async fn experimental_artifacts_get_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsGetRequest,
    ) -> Result<ArtifactContent, ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        let content = oc_core::artifact::Service::new(&self.app, &loc.location)
            .get(&req.artifact_id)
            .await
            .map_err(artifact_error)?;
        from_json(content)
    }

    pub(super) async fn experimental_artifacts_update_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsUpdateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        let loc = self
            .artifact_location(ctx, req.body.session_id.as_deref(), Some(&req.artifact_id))
            .await?;
        let body = req.body;
        let input = oc_core::artifact::UpdateInput {
            title: body.title,
            files: oc_core::artifact::js_entries(body.files)
                .into_iter()
                .map(|(k, v)| (k, v.into_bytes()))
                .collect(),
            entry: body.entry,
            session_id: body.session_id,
            complete: false,
        };
        let info = oc_core::artifact::Service::new(&self.app, &loc.location)
            .update(&req.artifact_id, input)
            .await
            .map_err(artifact_error)?;
        conv(&info)
    }

    pub(super) async fn experimental_artifacts_delete_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsDeleteRequest,
    ) -> Result<(), ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        oc_core::artifact::Service::new(&self.app, &loc.location)
            .remove(&req.artifact_id)
            .await
            .map_err(artifact_error)
    }

    pub(super) async fn experimental_artifacts_view_inherent(
        &self,
        ctx: &RequestContext,
        req: oc_server::backend::ArtifactViewRequest,
    ) -> Result<oc_server::backend::ArtifactView, ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        let service = oc_core::artifact::Service::new(&self.app, &loc.location);
        if req.bare {
            service.info(&req.artifact_id).map_err(artifact_error)?;
            let prefix = oc_core::artifact::view_url(&req.artifact_id);
            return Ok(oc_server::backend::ArtifactView::Redirect(format!(
                "{prefix}{}",
                req.search
            )));
        }
        match service.read_local_file(&req.artifact_id, req.path.as_deref()) {
            Ok(file) => Ok(oc_server::backend::ArtifactView::File {
                mime: file.mime,
                data: file.bytes.into(),
            }),
            Err(oc_core::artifact::Error::FileMissing { path, .. }) => {
                let message = format!("Artifact file not found: {path}");
                Err(ApiError::file_not_found_message(path, message))
            }
            Err(e) => Err(artifact_error(e)),
        }
    }
}

#[cfg(test)]
mod tests;
