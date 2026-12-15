//! Building a location's tool registries: native built-ins and MCP tools, artifact tools, and `post` plugin tools.

use std::sync::Arc;

use oc_tools::Registry;

use super::{Engine, full_codemode};
use crate::location::Location;

impl Engine {
    /// The tools the `post` built-in plugins register after the configured plugins' transforms: the
    /// browser plugin's `browser.*` tools.
    pub fn post_registry(&self, key: &str, mut registry: Registry) -> Registry {
        if self
            .app
            .plugins
            .builtin_enabled(key, crate::browser::PLUGIN_ID)
        {
            crate::browser::tools::register(&mut registry, &self.app.plugins.browsers, key);
        }
        registry
    }

    /// `registry` with the `opencode.tool.artifact` tools where `experimental.artifacts` is on (their
    /// description names the location's artifact providers, which plugins transform).
    pub async fn artifact_registry(
        &self,
        location: &Arc<Location>,
        mut registry: Registry,
    ) -> Registry {
        if !self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::artifact::tools::PLUGIN_ID)
        {
            return registry;
        }
        let tools = crate::artifact::tools::tools(&self.app, location).await;
        crate::artifact::tools::insert(&mut registry, tools);
        registry
    }

    /// The native tool registry of a location: built-ins plus its MCP tools.
    pub async fn base_registry(
        &self,
        location: &Location,
        mcp: &Arc<oc_mcp::manager::McpManager>,
    ) -> Registry {
        let key = location.key.as_str();
        let mut registry = self.registry.clone();
        self.apply_flags(&mut registry, location);
        self.prune_generators(&mut registry, location).await;
        self.apply_plugin_selection(&mut registry, location);
        self.add_plugin_tools(&mut registry, location, mcp);
        self.add_console_and_mcp_tools(&mut registry, key, mcp);
        registry
    }
}

impl Engine {
    /// Removes the tools whose flag is off and registers the machine tools.
    fn apply_flags(&self, registry: &mut Registry, location: &Location) {
        // `opencode.tool.todo` adds `todowrite` only while the `todo` flag is on (`Flag.enabled("todo")`).
        if !oc_config::flag::enabled(&location.entries, "todo") {
            registry.remove(oc_tools::tools::todo::NAME);
        }
        // `opencode.tool.env-secret` adds `request_secret` only while the
        // opt-in `env_secrets` flag is on.
        if !oc_config::flag::enabled(&location.entries, "env_secrets") {
            registry.remove(oc_tools::tools::env_secret::NAME);
        }
        // `opencode.tool.cd` adds `cd` only while the `machines` flag is on (`Flag.enabled("machines")`).
        let machines_enabled = oc_config::flag::enabled(&location.entries, "machines");
        if !machines_enabled {
            registry.remove(oc_tools::tools::cd::NAME);
        }
        crate::machine::tools::register(
            registry,
            self.app.machines.clone(),
            machines_enabled
                && self
                    .app
                    .plugins
                    .builtin_enabled(&location.key, "opencode.tool.machine"),
        );
    }

    /// Removes the image and video generation tools while no such model is available or config turned them off.
    async fn prune_generators(&self, registry: &mut Registry, location: &Location) {
        let key = location.key.as_str();
        // `opencode.tool.image-generate` registers its tool only while an image model is available. It is on by
        // default; `experimental.image_generate: false` is still honored for configs from when it was opt-in.
        let catalog = self
            .models
            .catalog_at(&location.entries, Some(key))
            .await
            .ok();
        let image_models = catalog
            .as_ref()
            .is_some_and(|c| !c.available_models_of(&["image".to_string()]).is_empty());
        let image_off = matches!(
            oc_config::fold::image_generate(&location.entries),
            Some(oc_config::schema::ImageGenerate::Enabled(false))
        );
        if !image_models || image_off {
            registry.remove(oc_tools::tools::image_generate::NAME);
        }
        // `opencode.tool.video-generate` registers its tool only while a video model is available and
        // `experimental.video_generate` is not explicitly `false`.
        let video_models = catalog
            .as_ref()
            .is_some_and(|c| !c.available_models_of(&["video".to_string()]).is_empty());
        let video_off = matches!(
            oc_config::fold::video_generate(&location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        );
        if !video_models || video_off {
            registry.remove(oc_tools::tools::video_generate::NAME);
        }
    }

    /// Applies plugin selection (`-opencode.tool.read`, `-*`, ...) and the full Code Mode tool variants.
    fn apply_plugin_selection(&self, registry: &mut Registry, location: &Location) {
        let key = location.key.as_str();
        // Built-in tool plugins removed by configuration (`-opencode.tool.read`, `-*`, ...).
        if let Some(enabled) = self.app.plugins.enabled(key) {
            for (id, tool) in registry.list() {
                if crate::plugins::tool_plugin(tool.as_ref())
                    .is_some_and(|p| !enabled.iter().any(|e| e == p))
                {
                    registry.remove(&id);
                }
            }
        }
        // `experimental.full_codemode` (off in releases unless turned on): shell, read, edit, write, patch and
        // websearch register as Code Mode tools, and grep, glob and webfetch don't register at all.
        if full_codemode(&location.entries) {
            for (id, tool) in registry.list() {
                if oc_tools::tools::code_mode::HIDDEN.contains(&id.as_str())
                    && tool.options().namespace.is_none()
                {
                    registry.remove(&id);
                } else if let Some(variant) = oc_tools::tools::code_mode::variant(&tool) {
                    let _ = registry.add(variant);
                }
            }
        }
    }

    /// Adds the built-in tool plugins that depend on the location's plugins, flags and models.
    fn add_plugin_tools(
        &self,
        registry: &mut Registry,
        location: &Location,
        mcp: &Arc<oc_mcp::manager::McpManager>,
    ) {
        let key = location.key.as_str();
        // v2.4.2 (`core/src/tool/plugin/mcp-events.ts`): registers only `list_mcp_events` (not `watch_mcp_event`).
        if self
            .app
            .plugins
            .enabled(key)
            .is_none_or(|enabled| enabled.iter().any(|e| e == crate::mcp_events::PLUGIN_ID))
        {
            let tool: Arc<dyn oc_tools::Tool> = crate::mcp_events::ListMcpEvents::new(mcp.clone());
            crate::plugins::insert_tools(registry, crate::mcp_events::PLUGIN_ID, vec![tool]);
        }
        // `opencode.tool.automation` adds its tools only while automations are enabled.
        if crate::automation::settings_of(&location.entries).enabled
            && self
                .app
                .plugins
                .enabled(key)
                .is_none_or(|enabled| enabled.iter().any(|e| e == crate::automation::PLUGIN_ID))
        {
            let _ = registry.namespace(crate::automation::tools::namespace());
            crate::plugins::insert_tools(
                registry,
                crate::automation::PLUGIN_ID,
                crate::automation::tools::tools(&self.automations),
            );
        }
        // `opencode.tool.classify` is added only while at least one decision model is available. The snapshot is
        // rebuilt as the model catalog changes, so the Code Mode tool appears/disappears with provider availability.
        let decision_models = self.app.plugins.catalog(key).is_some_and(|catalog| {
            !catalog
                .available_models_of(&["decision".to_string()])
                .is_empty()
        });
        if decision_models
            && self.app.plugins.enabled(key).is_none_or(|enabled| {
                enabled
                    .iter()
                    .any(|e| e == oc_tools::tools::classify::PLUGIN)
            })
        {
            crate::plugins::insert_tools(
                registry,
                oc_tools::tools::classify::PLUGIN,
                vec![Arc::new(oc_tools::tools::classify::ClassifyTool)],
            );
        }
        // `opencode.session.interrupt` is a Code Mode-only tool, but v2.4.6 exposes it without
        // requiring the experimental full Code Mode shell/tool bundle.
        if self.app.plugins.enabled(key).is_none_or(|enabled| {
            enabled
                .iter()
                .any(|e| e == oc_tools::tools::session_interrupt::PLUGIN)
        }) {
            crate::plugins::insert_tools(
                registry,
                oc_tools::tools::session_interrupt::PLUGIN,
                vec![Arc::new(
                    oc_tools::tools::session_interrupt::SessionInterruptTool,
                )],
            );
        }
        // Session search/read use the v2.4.2 FTS index and are exposed only while sqlite_fts is enabled.
        if oc_config::flag::enabled(&location.entries, "sqlite_fts")
            && self.app.plugins.enabled(key).is_none_or(|enabled| {
                enabled
                    .iter()
                    .any(|e| e == oc_tools::tools::session_search::PLUGIN)
            })
        {
            crate::plugins::insert_tools(
                registry,
                oc_tools::tools::session_search::PLUGIN,
                oc_tools::tools::session_search::tools(),
            );
        }
    }

    /// Adds the Console watch tools, the extra tools and the MCP server tools.
    fn add_console_and_mcp_tools(
        &self,
        registry: &mut Registry,
        key: &str,
        mcp: &Arc<oc_mcp::manager::McpManager>,
    ) {
        // The OpenCode Console plugin's `console_watch` tools, while the location watches (`opencode-watches.ts`).
        if let Some((namespace, tools)) = crate::console_watches::tools(key) {
            // The provider plugins register before every tool plugin, whose namespaces follow.
            let _ = registry.insert_namespace(0, namespace);
            crate::plugins::insert_tools(registry, crate::console_config::PLUGIN_ID, tools);
        }
        for tool in self.extra_tools.lock().iter() {
            let _ = registry.add(tool.clone());
        }
        for t in mcp.registered_tools() {
            let _ = registry.add(Arc::new(oc_tools::tools::mcp::McpTool::new(
                oc_tools::tools::mcp::McpToolInfo {
                    server: t.server.clone(),
                    name: t.name.clone(),
                    description: t.description.clone(),
                    input_schema: t.input_schema.clone(),
                    output_schema: t.output_schema.clone(),
                    codemode: t.codemode != Some(false),
                },
            )));
        }
    }
}
