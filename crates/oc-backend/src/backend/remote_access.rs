//! Managed policy that turns off remote access (`server/src/remote-access.ts` `RemoteAccess.make`, v2.4.6 #68919).

use oc_server::ApiError;

use crate::engine::Engine;

impl Engine {
    /// Managed policy is server-wide, so it is read from the server's base config location as loaded now: a Console
    /// workspace's policy counts once its plugin has loaded it.
    pub(super) async fn remote_access_denied_inherent(&self) -> Result<Option<String>, ApiError> {
        let directory = self.app.global.config.display().to_string();
        let loc = self.locations.get(&directory).await?;
        let statements = oc_config::policy::statements(&loc.location.entries);
        Ok(oc_config::policy::remote_access_denied(&statements))
    }
}
