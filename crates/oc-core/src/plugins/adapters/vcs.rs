//! Plugin-supplied VCS providers.

use super::super::Plugins;
use async_trait::async_trait;
use oc_plugin::ApiError;
use serde_json::{Value, json};
use std::sync::Weak;

/// Runs one operation of a native VCS provider for a plugin (`rs:vcs.<id>.<op>`).
pub(in super::super) async fn native_vcs(
    provider: &dyn crate::vcs::Provider,
    op: &str,
    input: Value,
) -> Result<Value, ApiError> {
    let scope =
        crate::vcs::Scope::from_json(&input).ok_or_else(|| ApiError::new("Invalid VCS scope"))?;
    let diff_error = |e: crate::vcs::ProviderError| match e {
        crate::vcs::ProviderError::Diff(e) => {
            ApiError::named(oc_git::vcs::DiffError::TAG, e.message)
        }
        crate::vcs::ProviderError::Other(m) => ApiError::new(m),
    };
    let json = |v: Result<Value, serde_json::Error>| v.map_err(|e| ApiError::new(e.to_string()));
    match op {
        "init" => provider
            .init(&scope)
            .await
            .map(|_| Value::Null)
            .map_err(ApiError::new),
        "info" => json(serde_json::to_value(
            provider.info(&scope).await.map_err(ApiError::new)?,
        )),
        "base" => json(serde_json::to_value(
            provider.base(&scope).await.map_err(diff_error)?,
        )),
        "branches" => json(serde_json::to_value(
            provider
                .branches(&scope, &crate::vcs::branch_options(&input))
                .await
                .map_err(ApiError::new)?,
        )),
        "status" => json(serde_json::to_value(
            provider.status(&scope).await.map_err(ApiError::new)?,
        )),
        _ => {
            let (mode, base, untracked, context) = crate::vcs::diff_args(&input);
            json(serde_json::to_value(
                provider
                    .diff(&scope, mode, base.as_deref(), untracked, context)
                    .await
                    .map_err(diff_error)?,
            ))
        }
    }
}

/// A VCS provider registered (or wrapped) by a plugin.
pub(in super::super) struct PluginVcs {
    pub(in super::super) plugins: Weak<Plugins>,
    pub(in super::super) key: String,
    pub(in super::super) id: String,
    pub(in super::super) name: String,
    pub(in super::super) init: Option<String>,
    pub(in super::super) info: String,
    pub(in super::super) base: Option<String>,
    pub(in super::super) branches: String,
    pub(in super::super) status: String,
    pub(in super::super) diff: String,
}

impl PluginVcs {
    pub(super) async fn call(
        &self,
        handle: &str,
        input: Value,
    ) -> Result<Value, oc_plugin::protocol::WireError> {
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| oc_plugin::protocol::WireError::new("Plugin host is not running"))?;
        plugins.call_handle(&self.key, handle, vec![input]).await
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        &self,
        handle: &str,
        input: Value,
    ) -> Result<T, String> {
        let value = self.call(handle, input).await.map_err(|e| e.message)?;
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    /// `review`: a provider's `Vcs.DiffError` passes through, anything else is generic.
    async fn review<T: serde::de::DeserializeOwned>(
        &self,
        handle: &str,
        input: Value,
    ) -> Result<T, crate::vcs::ProviderError> {
        let value = self.call(handle, input).await.map_err(|e| {
            // Only the core's own `Vcs.DiffError` (a wrapped native provider) passes through.
            if e.name.as_ref().map(|s| s.as_str()) == Some(oc_git::vcs::DiffError::TAG)
                && !oc_plugin::protocol::is_plugin_handle(handle)
            {
                crate::vcs::ProviderError::Diff(oc_git::vcs::DiffError { message: e.message })
            } else {
                crate::vcs::ProviderError::Other(e.message)
            }
        })?;
        serde_json::from_value(value).map_err(|e| crate::vcs::ProviderError::Other(e.to_string()))
    }
}

#[async_trait]
impl crate::vcs::Provider for PluginVcs {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn has_init(&self) -> bool {
        self.init.is_some()
    }
    fn has_base(&self) -> bool {
        self.base.is_some()
    }
    async fn init(&self, scope: &crate::vcs::Scope) -> Result<(), String> {
        let handle = self.init.as_deref().ok_or("unsupported")?;
        self.call(handle, scope.to_json())
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }
    async fn info(&self, scope: &crate::vcs::Scope) -> Result<oc_git::vcs::Info, String> {
        self.decode(&self.info, scope.to_json()).await
    }
    async fn base(
        &self,
        scope: &crate::vcs::Scope,
    ) -> Result<Option<oc_git::vcs::Base>, crate::vcs::ProviderError> {
        match &self.base {
            Some(handle) => self.review(handle, scope.to_json()).await,
            None => Ok(None),
        }
    }
    async fn branches(
        &self,
        scope: &crate::vcs::Scope,
        options: &oc_git::vcs::BranchOptions,
    ) -> Result<Vec<String>, String> {
        self.decode(&self.branches, crate::vcs::branches_input(scope, options))
            .await
    }
    async fn status(
        &self,
        scope: &crate::vcs::Scope,
    ) -> Result<Vec<oc_git::vcs::VcsFileStatus>, String> {
        self.decode(&self.status, scope.to_json()).await
    }
    async fn diff(
        &self,
        scope: &crate::vcs::Scope,
        mode: oc_git::vcs::Mode,
        base: Option<&str>,
        untracked: Option<oc_git::vcs::UntrackedMode>,
        context: u64,
    ) -> Result<Vec<oc_schema::types::FileDiff>, crate::vcs::ProviderError> {
        self.review(
            &self.diff,
            crate::vcs::diff_input(scope, mode, base, untracked, context),
        )
        .await
    }
}
