//! Engine helper operations used by the HTTP backend implementation.

use std::sync::Arc;

use oc_server::generated::{CredentialCreateRequest, CredentialEntry, ModelInfo};
use oc_server::{ApiError, RequestContext, SkillFileRequest};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{conv, defect, from_json};

use super::helpers::{credential_entries, integration_error, is_mcp_integration, mcp_not_found};

impl Engine {
    /// Read a skill file after resolving it within the skill directory.
    pub(super) async fn skill_file(
        &self,
        ctx: &RequestContext,
        req: SkillFileRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        use std::path::{Component, Path};
        if req.path.is_empty()
            || Path::new(&req.path)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(ApiError::file_not_found(req.path));
        }
        let loc = self.locations.get(&ctx.location.directory).await?;
        let skills = self.skills(&loc).await;
        let Some(skill) = skills.iter().find(|skill| skill.id == req.skill_id) else {
            return Err(ApiError::skill_not_found(req.skill_id));
        };
        if req.path == "SKILL.md" {
            return Ok(bytes::Bytes::from(skill.content.clone()));
        }
        if let Some((_, contents)) = skill.files.iter().find(|(path, _)| path == &req.path) {
            return Ok(bytes::Bytes::from(contents.clone()));
        }
        let root = skill
            .path
            .parent()
            .ok_or_else(|| ApiError::file_not_found(req.path.clone()))?;
        let candidate = tokio::fs::canonicalize(root.join(&req.path))
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        let root = tokio::fs::canonicalize(root)
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        if !candidate.starts_with(root) {
            return Err(ApiError::file_not_found(req.path));
        }
        let metadata = tokio::fs::metadata(&candidate)
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        if !metadata.is_file() {
            return Err(ApiError::file_not_found(req.path));
        }
        tokio::fs::read(candidate)
            .await
            .map(bytes::Bytes::from)
            .map_err(|_| ApiError::file_not_found(req.path))
    }

    /// `credential.create` at the global config location.
    pub(super) async fn credential_create_at(
        &self,
        loc: &crate::locations::Loc,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        let integrations = self.models().integrations_for(Some(&loc.key));
        self.require_connectable(&loc.key, &integrations, &req.body.integration_id)
            .await?;
        let b = req.body;
        let store = self.credentials();
        if let Some(id) = &b.id
            && store.get(id).await.map_err(defect)?.is_some()
        {
            return Err(ApiError::conflict(
                format!("Credential already exists: {id}"),
                Some(id.clone()),
            ));
        }
        let input = oc_ai::credentials::CreateCredential {
            id: b.id,
            integration_id: b.integration_id,
            value: conv(b.value)?,
            label: b.label,
            activate: b.activate,
        };
        let created = store.create(input).await.map_err(defect)?;
        let items = store.list(&created.integration_id).await.map_err(defect)?;
        let entry = credential_entries(&items).into_iter().find(|e| e["id"] == json!(created.id)).unwrap_or_else(|| {
            json!({"id": created.id, "integrationID": created.integration_id, "label": created.label, "active": false, "value": created.value})
        });
        from_json(entry)
    }

    /// Shell commands are per location upstream: one created elsewhere is not found here.
    pub(super) async fn owned_shell(&self, ctx: &RequestContext, id: &str) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let directory = loc.location.directory.to_string_lossy().into_owned();
        self.shell()
            .recover(
                &directory,
                ctx.location.workspace_id.as_deref(),
                loc.project_id(),
            )
            .await;
        let Ok(info) = self.shell().get(id) else {
            return Err(ApiError::shell_not_found(id));
        };
        let owner = self.shell_owner.lock().get(id).cloned();
        // A command taken back from the daemon belongs to the location it was started in.
        let recovered = self
            .shell()
            .location_of(id)
            .filter(|l| l.directory == directory)
            .map(|_| loc.key.clone());
        let owner = match owner.or(recovered) {
            Some(owner) => Some(owner),
            // A background shell the shell tool started belongs to its session's location (upstream's
            // location-scoped Shell service), so `run` can remove it when it cancels.
            None => match info.metadata.get("sessionID").and_then(Value::as_str) {
                Some(session) => self
                    .session_scope(session)
                    .await
                    .ok()
                    .map(|(_, l)| l.key.clone()),
                None => None,
            },
        };
        if owner.as_ref() != Some(&loc.key) {
            return Err(ApiError::shell_not_found(id));
        }
        Ok(())
    }

    /// `config.worktree.directory` of the project's canonical location.
    pub(super) async fn worktree_parent(&self, project_id: &str) -> Option<String> {
        let project = oc_core::project::get(&self.app.bus, project_id)
            .ok()
            .flatten()?;
        let canonical = project.get("canonical")?.as_str()?.to_string();
        let loc = self.locations.get(&canonical).await.ok()?;
        oc_config::fold::worktree_directory(
            &loc.location.entries,
            &self.app.global.home,
            std::path::Path::new(&canonical),
        )
        .map(|p| p.display().to_string())
    }

    /// The location's VCS service: the provider its registry selects (plugin `vcs` transforms
    /// included) over the location's scope.
    pub(super) async fn vcs(&self, ctx: &RequestContext) -> Result<oc_core::vcs::Vcs, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let registry = self.app.plugins.vcs(&loc.key, loc.vcs()).await;
        Ok(oc_core::vcs::Vcs {
            provider: registry.selected(loc.vcs()),
            scope: oc_core::vcs::Scope::of(&loc.location),
        })
    }

    /// The worktree strategies of a project's canonical checkout location (booted first, like
    /// upstream's `Worktree.load`).
    pub(super) async fn worktree_strategies(
        &self,
        project_id: &str,
    ) -> oc_core::worktree::Strategies {
        if let Some(dir) = oc_core::worktree::project_worktree(&self.app.bus, project_id)
            && std::path::Path::new(&dir).is_dir()
        {
            let _ = self.locations.get(&dir).await;
        }
        oc_core::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await
    }

    /// `model.list` with `?types=`: enabled models of the given types, chat when none are given
    /// (`Model.available(types)`). Unknown types list nothing.
    pub async fn model_list_of(
        &self,
        ctx: &RequestContext,
        types: &[String],
    ) -> Result<Vec<ModelInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        catalog
            .available_models_of(types)
            .into_iter()
            .map(conv)
            .collect()
    }

    /// `usage.limits` (`GET /api/experimental/usage/limits`): the usage limits of the OpenCode Console workspace
    /// the location is signed in to, `None` (`data: null`) when it is not; a Console that can't answer gives 503
    /// `{service: "opencode"}`.
    pub async fn usage_limits(&self, ctx: &RequestContext) -> Result<Option<Value>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.catalog(&loc).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        let user_agent = format!(
            "opencode/{}/{}/{}",
            oc_util::version::CHANNEL,
            self.app.version,
            oc_util::version::ARTIFACT
        );
        oc_core::usage_limits::get(
            &integrations,
            &oc_core::usage_limits::ReqwestHttp::default(),
            &user_agent,
        )
        .await
        .map_err(|e| ApiError::service_unavailable(e.message, Some("opencode".into())))
    }

    /// The location's web search service with its config `websearch` selection applied
    /// (`false` disables, a provider id pins; the config plugin runs after plugin transforms).
    pub(crate) fn configure_websearch(
        &self,
        loc: &crate::locations::Loc,
    ) -> Arc<oc_tools::websearch::WebSearch> {
        let websearch = self
            .app
            .plugins
            .websearch_for(&loc.key)
            .unwrap_or_else(|| self.websearch.clone());
        if let Some(selection) = oc_core::plugins::config_websearch_selection(&loc.location.entries)
        {
            websearch.set_config_selection(Some(selection));
        }
        websearch
    }

    /// PTYs are per location upstream: a PTY created elsewhere is not found here.
    pub(super) async fn owned_pty(&self, ctx: &RequestContext, id: &str) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        if self.pty_owner.lock().get(id) != Some(&loc.key) || self.app.ptys.get(id).is_err() {
            return Err(ApiError::pty_not_found(id));
        }
        Ok(())
    }

    pub(super) async fn mcp_for(
        &self,
        ctx: &RequestContext,
        server: &str,
    ) -> Result<Arc<oc_mcp::McpManager>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.mcp(&loc).await.ok_or_else(|| mcp_not_found(server))
    }

    /// `requireOwnedForm`: the form must exist and belong to the session.
    pub(super) fn owned_form(&self, session_id: &str, form_id: &str) -> Result<Value, ApiError> {
        let form = self
            .app
            .forms
            .get(form_id)
            .map_err(|_| ApiError::form_not_found(form_id))?;
        if form.get("sessionID").and_then(Value::as_str) != Some(session_id) {
            return Err(ApiError::form_not_found(form_id));
        }
        Ok(form)
    }

    /// `ManagedPolicy.statements(config.entries())` of a location: every config statement, whether or not the
    /// `opencode.config.policy` plugin runs.
    pub(super) async fn statements(
        &self,
        directory: &str,
    ) -> Result<Vec<oc_config::policy::Statement>, ApiError> {
        let loc = self.locations.get(directory).await?;
        Ok(oc_config::policy::statements(&loc.location.entries))
    }

    /// `requireConnectable`: `integration.connect` decides which integrations can be connected (MCP logins skip it).
    pub(super) async fn require_connectable(
        &self,
        directory: &str,
        integrations: &oc_ai::credentials::Integrations,
        id: &str,
    ) -> Result<(), ApiError> {
        if integrations
            .get(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|i| is_mcp_integration(&i))
        {
            return Ok(());
        }
        let statements = self.statements(directory).await?;
        match oc_config::policy::connect_denial(&statements, id) {
            Some(denied) => Err(ApiError::invalid_request(format!(
                "{}: connecting {id} is not allowed",
                denied.message
            ))
            .with_kind("integration_policy")),
            None => Ok(()),
        }
    }

    pub(super) fn credentials(&self) -> &Arc<dyn oc_ai::credentials::CredentialStore> {
        self.models().integrations.store()
    }

    /// `Plugin.awaitActivation`: building the catalog registers integrations and their methods.
    /// Returns the location's integration registry (upstream `Integration` is location-scoped).
    pub(super) async fn integrations_ready(
        &self,
        ctx: &RequestContext,
    ) -> Result<Arc<oc_ai::credentials::Integrations>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.catalog(&loc).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        // `WellKnownPlugin`: persisted sources contribute command login methods.
        match self.wellknown.entries().await {
            Ok(entries) => oc_ai::credentials::wellknown::register(&integrations, &entries),
            Err(e) => tracing::warn!(error = %e, "failed to load wellknown sources"),
        }
        // The MCP layer registers every remote server as an OAuth integration.
        if let Some(mcp) = self.mcp(&loc).await {
            oc_core::mcp::register_integrations(&integrations, &mcp);
        }
        Ok(integrations)
    }

    pub(super) async fn integration(
        &self,
        integrations: &oc_ai::credentials::Integrations,
        id: &str,
    ) -> Result<oc_ai::credentials::integration::IntegrationInfo, ApiError> {
        match integrations.get(id).await.map_err(integration_error)? {
            Some(i) => Ok(i),
            None => Err(ApiError::integration_not_found(id)),
        }
    }

    /// `FormLocationMiddleware`: `global` selects the request location.
    pub(super) async fn form_scope(
        &self,
        ctx: &RequestContext,
        session_id: &str,
    ) -> Result<Arc<crate::locations::Loc>, ApiError> {
        if session_id == "global" {
            return self.locations.get(&ctx.location.directory).await;
        }
        Ok(self.session_scope(session_id).await?.1)
    }
}

impl Engine {
    /// The location of an artifact route after validation (`server/src/handlers/artifact.ts`
    /// `inLocation`): an explicit directory, else the session's, else the stored artifact's, else the
    /// request's; booted (2.2.7 no longer waits for its plugins).
    pub(super) async fn artifact_location(
        &self,
        ctx: &RequestContext,
        session_id: Option<&str>,
        artifact_id: Option<&str>,
    ) -> Result<Arc<crate::locations::Loc>, ApiError> {
        let directory = if ctx.explicit_location {
            ctx.location.directory.clone()
        } else if let Some(session_id) = session_id {
            self.session(session_id)?.location.directory
        } else {
            artifact_id
                .and_then(|id| oc_core::artifact::locate(&self.app.db, id))
                .unwrap_or_else(|| ctx.location.directory.clone())
        };
        self.locations.get(&directory).await
    }
}

impl Engine {
    pub(super) async fn machines_enabled(&self, _ctx: &RequestContext) -> Result<bool, ApiError> {
        // Upstream reads the flag from the server's base configuration location
        // (`handlers/machine.ts` `baseConfigMachinesEnabled`: `Flag.enabled("machines")` provided
        // with the location at `global.config`), not from the request's location; a location that
        // cannot load leaves machines disabled. Resolving that location also persists its project,
        // as upstream's `Location.get` does.
        let directory = self.app.global.config.display().to_string();
        let Ok(loc) = self.locations.get(&directory).await else {
            return Ok(false);
        };
        Ok(oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("machines")
        .is_some_and(|flag| flag.enabled))
    }

    pub(super) async fn require_machines(&self, ctx: &RequestContext) -> Result<(), ApiError> {
        if !self.machines_enabled(ctx).await? {
            return Err(ApiError::forbidden(crate::automations::MACHINES_DISABLED));
        }
        Ok(())
    }

    pub(super) async fn session_asset_enabled(&self) -> bool {
        let directory = self.app.global.config.display().to_string();
        let Ok(loc) = self.locations.get(&directory).await else {
            return false;
        };
        oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("session_asset")
        .is_some_and(|flag| flag.enabled)
    }
}
