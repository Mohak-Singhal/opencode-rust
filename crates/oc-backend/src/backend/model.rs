//! Model and provider catalog endpoints.

use oc_server::generated::{
    ModelInfo, ModelListRequest, ProviderGetRequest, ProviderInfo, ProviderListRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

impl Engine {
    pub(super) async fn model_list_inherent(
        &self,
        ctx: &RequestContext,
        req: ModelListRequest,
    ) -> Result<Vec<ModelInfo>, ApiError> {
        // `?types=`: any string (`Model.Type` is open-ended), in request order.
        let types: Vec<String> = req
            .types
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| serde_json::to_value(t).ok()?.as_str().map(String::from))
            .collect();
        self.model_list_of(ctx, &types).await
    }

    pub(super) async fn provider_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: ProviderListRequest,
    ) -> Result<Vec<ProviderInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        catalog
            .available_providers()
            .into_iter()
            .map(conv)
            .collect()
    }

    pub(super) async fn provider_get_inherent(
        &self,
        ctx: &RequestContext,
        req: ProviderGetRequest,
    ) -> Result<ProviderInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        match catalog.provider(&req.provider_id) {
            Some(p) => conv(p),
            None => Err(ApiError::provider_not_found(req.provider_id)),
        }
    }
}
