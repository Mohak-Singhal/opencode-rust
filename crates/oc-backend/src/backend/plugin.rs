//! Plugin inventory endpoints: list, version check, update and GUI lookup.

use oc_server::generated::{
    PluginCheckRequest, PluginGuiBundle, PluginGuiRequest, PluginInfo, PluginListRequest,
    PluginUpdateRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::from_json;

use super::helpers::package_targets;

impl Engine {
    pub(super) async fn plugin_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: PluginListRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.app
            .plugins
            .inventory(&loc.key)
            .into_iter()
            .map(from_json)
            .collect()
    }

    pub(super) async fn plugin_check_inherent(
        &self,
        ctx: &RequestContext,
        req: PluginCheckRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let inventory = self.app.plugins.inventory(&loc.key);
        let targets = package_targets(&inventory);
        if let Some(t) = req.body.target.as_ref().filter(|t| !targets.contains(t)) {
            return Err(ApiError::invalid_request(format!(
                "Plugin package is not in the current server inventory: {t}"
            ))
            .with_field("target"));
        }
        let selected: Vec<String> = targets
            .into_iter()
            .filter(|t| req.body.target.as_ref().is_none_or(|s| s == t))
            .collect();
        let mut outdated = std::collections::HashMap::new();
        for target in &selected {
            outdated.insert(target.clone(), self.plugin_outdated(target).await);
        }
        inventory
            .into_iter()
            .map(|mut plugin| {
                let target = plugin
                    .pointer("/source/target")
                    .and_then(Value::as_str)
                    .map(String::from);
                if plugin.pointer("/source/type").and_then(Value::as_str) == Some("package")
                    && let Some(target) = target
                    && let Some(flag) = outdated.get(&target)
                {
                    let source = plugin["source"].clone();
                    let mut next = json!({ "type": "package", "target": target });
                    if let Some(v) = source.get("version") {
                        next["version"] = v.clone();
                    }
                    if *flag {
                        next["outdated"] = json!(true);
                    }
                    if source.get("updating").and_then(Value::as_bool) == Some(true) {
                        next["updating"] = json!(true);
                    }
                    plugin["source"] = next;
                }
                from_json(plugin)
            })
            .collect()
    }

    pub(super) async fn plugin_update_inherent(
        &self,
        ctx: &RequestContext,
        req: PluginUpdateRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let targets = package_targets(&self.app.plugins.inventory(&loc.key));
        let unknown: Vec<String> = req
            .body
            .targets
            .iter()
            .filter(|t| !targets.contains(t))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(ApiError::invalid_request(format!(
                "Plugin packages are not in the current server inventory: {}",
                unknown.join(", ")
            ))
            .with_field("targets"));
        }
        let mut failures = vec![];
        for target in &req.body.targets {
            if let Err(e) = self.plugin_install_update(target).await {
                failures.push(format!("{target}: {e}"));
            }
        }
        if !req.body.targets.is_empty() {
            self.app.plugins.load(loc.location.clone(), true).await;
        }
        if !failures.is_empty() {
            return Err(ApiError::service_unavailable(
                format!("Failed to update plugin packages: {}", failures.join("; ")),
                Some("plugin".into()),
            ));
        }
        Ok(())
    }

    pub(super) async fn plugin_gui_inherent(
        &self,
        ctx: &RequestContext,
        req: PluginGuiRequest,
    ) -> Result<PluginGuiBundle, ApiError> {
        // No plugin ships a `./gui-experimental` bundle to opencode-rs (GUI plugins are desktop-only).
        self.locations.get(&ctx.location.directory).await?;
        Err(ApiError::plugin_not_found(
            req.id.clone(),
            format!(
                "No active plugin with a ./gui-experimental manifest: {}",
                req.id
            ),
        ))
    }
}
