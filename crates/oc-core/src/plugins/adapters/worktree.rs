//! Plugin-supplied worktree strategies.

use super::super::Plugins;
use async_trait::async_trait;
use oc_plugin::ApiError;
use serde_json::{Value, json};
use std::sync::Weak;

/// Runs one operation of a native worktree strategy for a plugin (`rs:worktree.<id>.<op>`).
pub(in super::super) async fn native_worktree(
    strategy: &dyn crate::worktree::Strategy,
    op: &str,
    input: Value,
) -> Result<Value, ApiError> {
    let error = |e: crate::worktree::StrategyError| match e {
        crate::worktree::StrategyError::Worktree {
            message,
            force_required,
        } => {
            let mut e = ApiError::named("Worktree.OperationError", message.clone());
            e.data = Some(json!({ "message": message, "forceRequired": force_required }));
            e
        }
        crate::worktree::StrategyError::DirectoryUnavailable(directory) => {
            let mut e = ApiError::named(
                "Worktree.DirectoryUnavailableError",
                format!("Worktree directory unavailable: {directory}"),
            );
            e.data = Some(json!({ "directory": directory }));
            e
        }
        crate::worktree::StrategyError::Other(message) => ApiError::new(message),
    };
    let path = |k: &str| {
        input
            .get(k)
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
            .ok_or_else(|| ApiError::new(format!("Missing {k}")))
    };
    match op {
        "create" => {
            let created = strategy
                .create(
                    &path("directory")?,
                    &path("sourceDirectory")?,
                    input.get("branch").and_then(Value::as_str),
                )
                .await
                .map_err(error)?;
            Ok(json!({ "directory": created.display().to_string() }))
        }
        "remove" => {
            let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
            strategy
                .remove(&path("directory")?, force)
                .await
                .map(|_| Value::Null)
                .map_err(error)
        }
        _ => {
            let root = input
                .as_str()
                .ok_or_else(|| ApiError::new("Expected a directory"))?;
            let entries = strategy
                .list(std::path::Path::new(root))
                .await
                .map_err(error)?;
            serde_json::to_value(entries).map_err(|e| ApiError::new(e.to_string()))
        }
    }
}

/// A worktree strategy registered (or wrapped) by a plugin.
pub(in super::super) struct PluginStrategy {
    pub(in super::super) plugins: Weak<Plugins>,
    pub(in super::super) key: String,
    pub(in super::super) id: String,
    pub(in super::super) create: String,
    pub(in super::super) remove: String,
    pub(in super::super) list: String,
}

impl PluginStrategy {
    pub(super) async fn call(
        &self,
        handle: &str,
        input: Value,
    ) -> Result<Value, crate::worktree::StrategyError> {
        let plugins = self.plugins.upgrade().ok_or_else(|| {
            crate::worktree::StrategyError::Other("Plugin host is not running".into())
        })?;
        plugins
            .call_handle(&self.key, handle, vec![input])
            .await
            .map_err(|e| {
                // `operationError` keeps git and operation errors as they are.
                let directory = e
                    .data
                    .as_ref()
                    .and_then(|d| d.get("directory"))
                    .and_then(Value::as_str);
                if let (Some("Worktree.DirectoryUnavailableError"), Some(directory)) =
                    (e.name.as_ref().map(|s| s.as_str()), directory)
                {
                    crate::worktree::StrategyError::DirectoryUnavailable(directory.to_string())
                } else if matches!(
                    e.name.as_ref().map(|s| s.as_str()),
                    Some("Worktree.OperationError" | "Git.WorktreeError")
                ) {
                    let force_required = e
                        .data
                        .as_ref()
                        .and_then(|d| d.get("forceRequired"))
                        .and_then(Value::as_bool);
                    crate::worktree::StrategyError::Worktree {
                        message: e.message,
                        force_required,
                    }
                } else {
                    crate::worktree::StrategyError::Other(e.message)
                }
            })
    }
}

#[async_trait]
impl crate::worktree::Strategy for PluginStrategy {
    fn id(&self) -> &str {
        &self.id
    }
    async fn create(
        &self,
        directory: &std::path::Path,
        source: &std::path::Path,
        branch: Option<&str>,
    ) -> Result<std::path::PathBuf, crate::worktree::StrategyError> {
        let mut input = json!({ "sourceDirectory": source.display().to_string(), "directory": directory.display().to_string() });
        if let Some(branch) = branch {
            input["branch"] = json!(branch);
        }
        let out = self.call(&self.create, input).await?;
        // `Worktree.Info`: `{directory: AbsolutePath}`.
        out.get("directory")
            .and_then(Value::as_str)
            .filter(|d| std::path::Path::new(d).has_root())
            .map(std::path::PathBuf::from)
            .ok_or_else(|| {
                crate::worktree::StrategyError::Other(format!(
                    "Expected an absolute path at [\"directory\"], got {out}"
                ))
            })
    }
    async fn remove(
        &self,
        directory: &std::path::Path,
        force: bool,
    ) -> Result<(), crate::worktree::StrategyError> {
        self.call(
            &self.remove,
            json!({ "directory": directory.display().to_string(), "force": force }),
        )
        .await
        .map(|_| ())
    }
    async fn list(
        &self,
        root: &std::path::Path,
    ) -> Result<Vec<oc_git::ListEntry>, crate::worktree::StrategyError> {
        let out = self
            .call(&self.list, json!(root.display().to_string()))
            .await?;
        serde_json::from_value(out)
            .map_err(|e| crate::worktree::StrategyError::Other(e.to_string()))
    }
}
