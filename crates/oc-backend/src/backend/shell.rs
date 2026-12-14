//! Shell endpoints: discovery (`config.shells`, `shell.list`) and owned shell lifecycle/output.

use oc_server::generated::{
    ConfigShellOption, ConfigShellsRequest, ShellCreateRequest, ShellGetRequest, ShellInfo,
    ShellListRequest, ShellOutputData, ShellOutputRequest, ShellRemoveRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::Value;

use crate::engine::Engine;
use crate::util::{conv, defect, from_json};

impl Engine {
    pub(super) async fn shell_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: ShellListRequest,
    ) -> Result<Vec<ShellInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Booting the location's Shell takes back the commands the daemon still runs for it.
        let directory = loc.location.directory.to_string_lossy().into_owned();
        self.shell()
            .recover(
                &directory,
                ctx.location.workspace_id.as_deref(),
                loc.project_id(),
            )
            .await;
        let owned = self.shell_owner.lock().clone();
        let shell = self.shell();
        shell
            .list()
            .into_iter()
            .filter(|s| match owned.get(&s.id) {
                Some(owner) => owner == &loc.key,
                None => shell
                    .location_of(&s.id)
                    .is_some_and(|l| l.directory == directory),
            })
            .map(conv)
            .collect()
    }

    pub(super) async fn shell_create_inherent(
        &self,
        ctx: &RequestContext,
        req: ShellCreateRequest,
    ) -> Result<ShellInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let b = req.body;
        let metadata: oc_schema::Metadata = b.metadata.map(conv).transpose()?.unwrap_or_default();
        // Session environment when the command belongs to a session, else the process environment.
        let session_env = metadata
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("ses"))
            .and_then(|s| self.app.environments.lock().get(s).cloned());
        let mut env: std::collections::HashMap<String, String> =
            session_env.unwrap_or_else(|| std::env::vars().collect());
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("OPENCODE_TERMINAL".into(), "1".into());
        let mut invocation = oc_tools::host::ShellInvocation {
            command: b.command,
            cwd: b
                .cwd
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| loc.key.clone()),
            timeout: b.timeout.unwrap_or(0).max(0) as u64,
            shell: oc_tools::shell::select::resolve(
                oc_tools::shell::select::Priority::Config,
                oc_config::fold::shell(&loc.location.entries),
                Some(&self.app.global.bin),
            ),
            env,
        };
        self.app
            .plugins
            .shell_before(&loc.key, &mut invocation)
            .await
            .map_err(ApiError::defect)?;
        // Core errors become defects (500), like upstream's `Effect.orDie`.
        let placement = oc_tools::shell::daemon::Placement {
            project_id: loc.project_id().to_string(),
            directory: loc.location.directory.to_string_lossy().into_owned(),
            workspace_id: ctx.location.workspace_id.clone(),
            tool_call: None,
            waited: false,
        };
        let info = self
            .shell()
            .create(&invocation, metadata, &placement)
            .await
            .map_err(ApiError::defect)?;
        self.shell_owner
            .lock()
            .insert(info.id.clone(), loc.key.clone());
        conv(info)
    }

    pub(super) async fn shell_get_inherent(
        &self,
        ctx: &RequestContext,
        req: ShellGetRequest,
    ) -> Result<ShellInfo, ApiError> {
        self.owned_shell(ctx, &req.id).await?;
        conv(
            self.shell()
                .get(&req.id)
                .map_err(|_| ApiError::shell_not_found(&req.id))?,
        )
    }

    pub(super) async fn shell_remove_inherent(
        &self,
        ctx: &RequestContext,
        req: ShellRemoveRequest,
    ) -> Result<(), ApiError> {
        // Missing is a no-op.
        if self.owned_shell(ctx, &req.id).await.is_ok() {
            let _ = self.shell().remove(&req.id);
            self.shell_owner.lock().remove(&req.id);
        }
        Ok(())
    }

    pub(super) async fn shell_output_inherent(
        &self,
        ctx: &RequestContext,
        req: ShellOutputRequest,
    ) -> Result<ShellOutputData, ApiError> {
        self.owned_shell(ctx, &req.id).await?;
        let page = self
            .shell()
            .output(
                &req.id,
                req.cursor.map(|c| c.max(0) as u64),
                req.limit.map(|l| l.max(0) as u64),
            )
            .map_err(|_| ApiError::shell_not_found(&req.id))?;
        conv(page)
    }

    pub(super) async fn config_shells_inherent(
        &self,
        ctx: &RequestContext,
        _req: ConfigShellsRequest,
    ) -> Result<Vec<ConfigShellOption>, ApiError> {
        self.locations.get(&ctx.location.directory).await?;
        let bin = self.app.global.bin.clone();
        let items = tokio::task::spawn_blocking(move || crate::shells::list(&bin))
            .await
            .map_err(defect)?;
        items.into_iter().map(from_json).collect()
    }
}
