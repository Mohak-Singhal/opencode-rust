//! Browser tunnel upgrade endpoint (`experimental.browser_tunnel`).

use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;

use super::transport::BrowserTunnelSessionImpl;

impl Engine {
    pub(super) async fn experimental_browser_tunnel_inherent(
        &self,
        ctx: &RequestContext,
        req: oc_server::BrowserTunnelRequest,
    ) -> Result<Box<dyn oc_server::BrowserTunnelSession>, ApiError> {
        use oc_core::browser::gateway::{self, Upgrade};
        if req.protocol != gateway::STREAM_PROTOCOL_VERSION {
            return Err(ApiError::invalid_request(
                "Unsupported browser tunnel protocol",
            ));
        }
        let loc = self.locations.get(&ctx.location.directory).await?;
        let enabled = oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("browser_stream_tunnel")
        .is_some_and(|flag| flag.enabled);
        if !enabled
            || !self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::browser::PLUGIN_ID)
        {
            return Err(ApiError::forbidden("Browser stream tunnels are disabled"));
        }
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        let upgrade = Upgrade {
            ticket: req.ticket,
            location,
            session_id: req.session_id,
            connection_id: req.connection_id,
            protocol: req.protocol,
        };
        let binding = self
            .app
            .plugins
            .browsers
            .consume_tunnel_ticket(&upgrade)
            .ok_or_else(|| ApiError::unauthorized("Invalid or expired browser tunnel ticket"))?;
        Ok(Box::new(BrowserTunnelSessionImpl {
            browsers: self.app.plugins.browsers.clone(),
            binding,
        }))
    }
}
