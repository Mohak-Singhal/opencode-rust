//! Web search query endpoint.

use oc_server::generated::{WebSearchResponseEncoded, WebsearchQueryRequest};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

impl Engine {
    pub(super) async fn websearch_query_inherent(
        &self,
        ctx: &RequestContext,
        req: WebsearchQueryRequest,
    ) -> Result<WebSearchResponseEncoded, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let websearch = self.configure_websearch(&loc);
        use oc_tools::websearch::WebSearchError as W;
        match websearch
            .query(
                &req.body.query,
                req.body.provider_id.as_deref(),
                None,
                &|_| {},
            )
            .await
        {
            Ok(r) => conv(r),
            Err(W::ProviderRequired) => {
                Err(ApiError::invalid_request("Web search provider is required")
                    .with_kind("websearch_provider_required")
                    .with_field("providerID"))
            }
            Err(W::ProviderNotFound(id)) => Err(ApiError::invalid_request(format!(
                "Web search provider not found: {id}"
            ))
            .with_kind("websearch_provider_not_found")
            .with_field("providerID")),
            Err(W::Disabled) => {
                Err(ApiError::invalid_request("Web search is disabled")
                    .with_kind("websearch_disabled"))
            }
            Err(W::Request { provider_id, .. }) => Err(ApiError::service_unavailable(
                format!("Web search request failed: {provider_id}"),
                Some(provider_id),
            )),
        }
    }
}
