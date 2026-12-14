//! Location and agent endpoints (`location.get`, `agent.*`).

use oc_server::generated::{
    AgentGetRequest, AgentInfo, AgentListRequest, LocationGetRequest, LocationPublicInfo,
    LocationPublicInfoProject,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;

impl Engine {
    pub(super) async fn location_get_inherent(
        &self,
        ctx: &RequestContext,
        _req: LocationGetRequest,
    ) -> Result<LocationPublicInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        Ok(LocationPublicInfo {
            directory: loc.key.clone(),
            project: LocationPublicInfoProject {
                id: loc.project_id().to_string(),
                directory: loc.project_directory().display().to_string(),
                canonical: loc.location.project.canonical.display().to_string(),
            },
        })
    }

    pub(super) async fn agent_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: AgentListRequest,
    ) -> Result<Vec<AgentInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // 2.2.7 (#62796): the agents loaded so far; plugin agents announce themselves with `agent.updated`.
        self.agents(&loc)
            .await
            .list()
            .into_iter()
            .map(crate::util::agent_info)
            .collect()
    }

    pub(super) async fn agent_get_inherent(
        &self,
        ctx: &RequestContext,
        req: AgentGetRequest,
    ) -> Result<AgentInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        match self.agents(&loc).await.items.get(&req.agent_id) {
            Some(a) => crate::util::agent_info(a),
            None => Err(ApiError::agent_not_found(req.agent_id)),
        }
    }
}
