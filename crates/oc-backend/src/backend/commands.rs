//! Command, skill and reference listing endpoints.

use oc_server::generated::{
    CommandInfo, CommandListRequest, ReferenceInfo, ReferenceListRequest, SkillInfo,
    SkillListRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::json;

use crate::engine::Engine;
use crate::util::from_json;

impl Engine {
    pub(super) async fn command_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: CommandListRequest,
    ) -> Result<Vec<CommandInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.commands(&loc)
            .await
            .into_iter()
            .map(|(name, (description, _))| {
                let mut v = json!({"name": name});
                if let Some(d) = description {
                    v["description"] = json!(d);
                }
                from_json(v)
            })
            .collect()
    }

    pub(super) async fn skill_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: SkillListRequest,
    ) -> Result<Vec<SkillInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let skills = self.skills(&loc).await;
        skills
            .iter()
            .map(|s| from_json(crate::catalog::skill_json(s)))
            .collect()
    }

    pub(super) async fn reference_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: ReferenceListRequest,
    ) -> Result<Vec<ReferenceInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.app
            .plugins
            .references(&loc.location, &self.app.global)
            .await
            .iter()
            .map(|r| from_json(r.to_json()))
            .collect()
    }
}
