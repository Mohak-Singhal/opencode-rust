//! Config endpoints: experimental flag lookup and config updates.

use oc_server::generated::{ExperimentalConfigUpdateRequest, ExperimentalFlagGetRequest};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::defect;

impl Engine {
    pub(super) async fn experimental_flag_get_inherent(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalFlagGetRequest,
    ) -> Result<indexmap::IndexMap<String, bool>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let flags = oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        );
        let mut result = indexmap::IndexMap::new();
        for key in [
            "full_codemode",
            "mcp_apps",
            "env_secrets",
            "sidebar_multi_select",
            "no_project",
        ] {
            if let Some(flag) = flags.get(key) {
                result.insert(key.to_string(), flag.enabled);
            }
        }
        Ok(result)
    }

    pub(super) async fn experimental_config_update_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalConfigUpdateRequest,
    ) -> Result<(), ApiError> {
        self.locations.get(&ctx.location.directory).await?;
        let dir = self.app.global.config.clone();
        let shell = req.body.shell;
        tokio::task::spawn_blocking(move || oc_config::load::update_shell(&dir, shell.as_deref()))
            .await
            .map_err(defect)?
            .map_err(defect)?;
        // Reload every loaded location; core announces `config.updated` (which drops our cached
        // services) when its configuration changed.
        for key in self.locations.keys() {
            match &self.runner {
                Some(r) => {
                    if let Err(e) = r.reload_location(&key).await {
                        tracing::warn!(location = key, error = %e, "configuration reload failed");
                    }
                }
                None => self.locations.forget(&key),
            }
        }
        Ok(())
    }
}
