//! Native adapters for tools, VCS, strategies, search, and OAuth supplied by plugins.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use oc_plugin::{ApiError, LocationRef};
use oc_schema::ToolContent;
use oc_tools::tool::{DefinitionContext, ToolOptions};
use oc_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use serde_json::{Value, json};

use super::Plugins;
use super::catalog::{codemode_overrides, metadata_of, options_from_json};

/// A native tool whose registration a plugin edited (description, schema or options) without
/// replacing its executor.
pub struct EditedTool {
    inner: Arc<dyn Tool>,
    description: String,
    input: Value,
    output: Option<Value>,
    /// `Some` when the edited registration names its `freeform` encoding (`null` drops it); `None` keeps the
    /// native tool's.
    freeform: Option<Option<oc_schema::Freeform>>,
    options: ToolOptions,
}

impl EditedTool {
    pub(super) fn new(inner: Arc<dyn Tool>, item: &Value) -> Self {
        EditedTool {
            description: item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            input: item
                .get("input")
                .cloned()
                .unwrap_or(json!({ "type": "object", "properties": {} })),
            output: item.get("output").cloned(),
            freeform: item
                .get("freeform")
                .map(|f| serde_json::from_value(f.clone()).ok()),
            options: options_from_json(item.get("options")),
            inner,
        }
    }
}

#[async_trait]
impl Tool for EditedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn options(&self) -> ToolOptions {
        self.options.clone()
    }
    fn definition(&self, ctx: &DefinitionContext) -> ToolDefinition {
        let mut definition = self.inner.definition(ctx);
        definition.description = self.description.clone();
        definition.input_schema = self.input.clone();
        definition.output_schema = self.output.clone();
        if let Some(freeform) = &self.freeform {
            definition.freeform = freeform.clone();
        }
        definition
    }
    fn advertised(&self, ctx: &DefinitionContext) -> bool {
        self.inner.advertised(ctx)
    }
    fn validate(&self, input: &Value) -> Vec<oc_tools::validate::Issue> {
        self.inner.validate(input)
    }
    fn prepare_input(&self, input: Value) -> Value {
        self.inner.prepare_input(input)
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        self.inner.execute(input, ctx).await
    }
}

/// A tool whose executor lives in the plugin sidecar (a plugin tool, or a native tool a plugin
/// wrapped). Input decoding, output encoding and content normalisation happen in the sidecar with
/// upstream's tool runtime.
pub struct PluginTool {
    plugins: Weak<Plugins>,
    key: String,
    handle: String,
    name: String,
    description: String,
    input: Value,
    output: Option<Value>,
    /// The tool's declared freeform encoding (`Tool.Info.freeform`).
    freeform: Option<oc_schema::Freeform>,
    options: ToolOptions,
    /// The registration's `options` as sent, for the Code Mode overrides in `codemode`.
    raw_options: Option<Value>,
}

impl PluginTool {
    pub(super) fn new(plugins: Weak<Plugins>, key: String, handle: String, item: &Value) -> Self {
        PluginTool {
            plugins,
            key,
            handle,
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            description: item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            input: item
                .get("input")
                .cloned()
                .unwrap_or(json!({ "type": "object", "properties": {} })),
            output: item.get("output").cloned(),
            freeform: item
                .get("freeform")
                .and_then(|f| serde_json::from_value(f.clone()).ok()),
            options: options_from_json(item.get("options")),
            raw_options: item.get("options").cloned(),
        }
    }
}

#[async_trait]
impl Tool for PluginTool {
    fn codemode_definition(&self) -> Option<ToolDefinition> {
        codemode_overrides(
            self.definition(&DefinitionContext::default()),
            self.raw_options.as_ref(),
        )
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn options(&self) -> ToolOptions {
        self.options.clone()
    }
    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let id = oc_tools::tool::effective_name(&self.name, self.options.namespace.as_deref());
        ToolDefinition::new(id, self.description.clone(), self.input.clone())
            .with_freeform(self.freeform.clone())
            .with_output(self.output.clone())
    }
    /// The sidecar validates with the plugin's own schema (upstream's runtime decode).
    fn validate(&self, _input: &Value) -> Vec<oc_tools::validate::Issue> {
        vec![]
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| ToolError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| ToolError::new("Plugin host is not running"))?
            .clone();
        let context = json!({ "sessionID": ctx.session_id, "agent": ctx.agent, "messageID": ctx.message_id, "id": ctx.call_id, "codemode": ctx.codemode });
        let call = ctx.call_id.clone();
        plugins.inflight.lock().insert(call.clone(), ctx.clone());
        let progress_ctx = ctx.clone();
        let progress: oc_plugin::ProgressFn = Arc::new(move |metadata: Value| {
            if let Some(m) = metadata_of(Some(&metadata)) {
                crate::bus::without_location(|| progress_ctx.progress(m));
            }
        });
        let location = LocationRef::new(self.key.clone());
        // A call the user can stop (2.3.0): while the tool awaits its stop (a Promise tool read its `signal`), the
        // step's stop reaches it through `tool.stop` instead of interrupting it.
        let listening = tokio_util::sync::CancellationToken::new();
        let listen: Option<oc_plugin::ListenFn> = ctx.stop.is_available().then(|| {
            let stop = ctx.stop.clone();
            let (host, location, call, listening) = (
                host.clone(),
                location.clone(),
                call.clone(),
                listening.clone(),
            );
            let current: Arc<parking_lot::Mutex<Option<tokio_util::sync::CancellationToken>>> =
                Default::default();
            let listen: oc_plugin::ListenFn = Arc::new(move |on: bool| {
                if let Some(previous) = current.lock().take() {
                    previous.cancel();
                }
                if !on {
                    return;
                }
                let Some(listener) = stop.listen() else {
                    return;
                };
                let done = listening.child_token();
                *current.lock() = Some(done.clone());
                let (host, location, call) = (host.clone(), location.clone(), call.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        _ = listener.stopped() => host.stop_tool(&location, &call),
                        _ = done.cancelled() => {}
                    }
                });
            });
            listen
        });
        let _listening = listening.drop_guard();
        let result = tokio::select! {
            r = host.execute_tool_with(&location, &self.handle, input, context, Some(progress), listen) => r,
            _ = ctx.cancel.cancelled() => {
                plugins.inflight.lock().remove(&call);
                return Err(ToolError::interrupted());
            }
        };
        plugins.inflight.lock().remove(&call);
        match result {
            Ok(value) => {
                let content: Vec<ToolContent> = value
                    .get("content")
                    .cloned()
                    .and_then(|c| serde_json::from_value(c).ok())
                    .unwrap_or_default();
                Ok(ToolResult {
                    output: value.get("output").cloned(),
                    content,
                    metadata: metadata_of(value.get("metadata")),
                })
            }
            Err(error) => {
                if let Some(decline) = error.declined {
                    return Err(declined_tool_error(decline));
                }
                let mut e = with_cause(ToolError::new(error.message), error.cause.map(|c| *c));
                if let Some(m) = metadata_of(error.metadata.as_ref()) {
                    e = e.with_metadata(m);
                }
                Err(e)
            }
        }
    }
}

/// Attaches the cause of a plugin `Tool.Error` (see [`oc_plugin::ToolError::cause`]) so the session error has
/// upstream's type.
pub fn with_cause(error: ToolError, cause: Option<(String, String)>) -> ToolError {
    let Some((kind, message)) = cause else {
        return error;
    };
    let cause = match kind.as_str() {
        "permission.rejected" => oc_tools::tool::ErrorCause::PermissionRejected(message),
        "tool.execution" => oc_tools::tool::ErrorCause::Tool(Box::new(ToolError::new(message))),
        _ => oc_tools::tool::ErrorCause::Error(message),
    };
    ToolError {
        cause: Some(cause),
        ..error
    }
}

/// The session-side failure of a decline that crossed the sidecar.
pub fn declined_tool_error(decline: oc_plugin::Decline) -> ToolError {
    match decline {
        oc_plugin::Decline::Permission => ToolError::declined(),
        oc_plugin::Decline::Question => ToolError::question_dismissed(),
    }
}

/// How a native tool failure crosses to a plugin that called the tool: a decline keeps its name so
/// the plugin host turns it back into the defect upstream's tools die with.
pub(super) fn native_tool_error(error: ToolError) -> ApiError {
    match error.kind {
        oc_tools::tool::ToolErrorKind::Declined | oc_tools::tool::ToolErrorKind::LocationClosed => {
            ApiError::named(
                oc_plugin::Decline::Permission.name(),
                oc_plugin::Decline::Permission.message(),
            )
        }
        oc_tools::tool::ToolErrorKind::QuestionDismissed => ApiError::named(
            oc_plugin::Decline::Question.name(),
            oc_plugin::Decline::Question.message(),
        ),
        _ => {
            let mut e = ApiError::named("Tool.Error", error.model_message());
            e.data = error
                .metadata
                .map(|m| Value::Object(m.into_iter().collect()));
            e
        }
    }
}

/// Runs one operation of a native VCS provider for a plugin (`rs:vcs.<id>.<op>`).
pub(super) async fn native_vcs(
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
pub(super) struct PluginVcs {
    pub(super) plugins: Weak<Plugins>,
    pub(super) key: String,
    pub(super) id: String,
    pub(super) name: String,
    pub(super) init: Option<String>,
    pub(super) info: String,
    pub(super) base: Option<String>,
    pub(super) branches: String,
    pub(super) status: String,
    pub(super) diff: String,
}

impl PluginVcs {
    async fn call(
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

/// Runs one operation of a native worktree strategy for a plugin (`rs:worktree.<id>.<op>`).
pub(super) async fn native_worktree(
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
pub(super) struct PluginStrategy {
    pub(super) plugins: Weak<Plugins>,
    pub(super) key: String,
    pub(super) id: String,
    pub(super) create: String,
    pub(super) remove: String,
    pub(super) list: String,
}

impl PluginStrategy {
    async fn call(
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

/// The location config's `websearch` selection (`opencode.config.websearch`): `false` disables,
/// `"random"`, or a provider id.
pub fn config_websearch_selection(
    entries: &[oc_config::schema::Entry],
) -> Option<oc_tools::websearch::Selection> {
    use oc_tools::websearch::Selection;
    oc_config::fold::websearch(entries).map(|w| match w {
        None => Selection::Disabled,
        Some("random") => Selection::Random,
        Some(p) => Selection::Provider(p.to_string()),
    })
}

/// A built-in web search provider a plugin registered under another id or name.
pub(super) struct RenamedSearch {
    pub(super) inner: Arc<dyn oc_tools::websearch::SearchProvider>,
    pub(super) info: oc_tools::websearch::ProviderInfo,
}

#[async_trait]
impl oc_tools::websearch::SearchProvider for RenamedSearch {
    fn info(&self) -> oc_tools::websearch::ProviderInfo {
        self.info.clone()
    }

    async fn execute(
        &self,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, oc_tools::websearch::ProviderError> {
        self.inner.execute(query).await
    }
}

/// A web search provider registered by a plugin.
pub(super) struct PluginSearch {
    pub(super) plugins: Weak<Plugins>,
    pub(super) key: String,
    pub(super) info: oc_tools::websearch::ProviderInfo,
    pub(super) handle: String,
}

#[async_trait]
impl oc_tools::websearch::SearchProvider for PluginSearch {
    fn info(&self) -> oc_tools::websearch::ProviderInfo {
        self.info.clone()
    }

    async fn execute(
        &self,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, oc_tools::websearch::ProviderError> {
        use oc_tools::websearch::ProviderError;
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| ProviderError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| ProviderError::new("Plugin host is not running"))?
            .clone();
        let out = host
            .invoke(
                &LocationRef::new(self.key.clone()),
                &self.handle,
                vec![json!({ "query": query })],
                None,
            )
            .await
            .map_err(|e| ProviderError::new(flow_error(e).message))?;
        serde_json::from_value(out).map_err(|e| ProviderError::new(e.to_string()))
    }
}

/// A plugin OAuth method: `authorize(answer)` runs in the sidecar inside a per-attempt scope; the
/// returned callback handle finishes the attempt.
pub(super) struct PluginOAuth {
    pub(super) plugins: Weak<Plugins>,
    pub(super) key: String,
    pub(super) integration_id: String,
    pub(super) info: oc_ai::credentials::integration::OAuthMethodInfo,
    pub(super) authorize: String,
    pub(super) refresh: Option<String>,
    /// The plugin API's `revoke` (2.4.1): signs the credential out remotely before it is removed.
    pub(super) revoke: Option<String>,
}

fn flow_error(e: oc_plugin::CallError) -> oc_ai::credentials::integration::FlowError {
    oc_ai::credentials::integration::FlowError::new(match e {
        oc_plugin::CallError::Remote(e) => e.message,
        other => other.to_string(),
    })
}

fn oauth_value(
    v: Value,
) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::OAuthValue> {
    match serde_json::from_value::<oc_ai::credentials::CredentialValue>(v) {
        Ok(oc_ai::credentials::CredentialValue::Oauth {
            method_id,
            refresh,
            access,
            expires,
            metadata,
        }) => Ok(oc_ai::credentials::OAuthValue {
            method_id,
            refresh,
            access,
            expires,
            metadata,
        }),
        _ => Err(oc_ai::credentials::integration::FlowError::new(
            "Invalid OAuth credential from plugin",
        )),
    }
}

#[async_trait]
impl oc_ai::credentials::OAuthMethod for PluginOAuth {
    fn integration_id(&self) -> String {
        self.integration_id.clone()
    }

    fn info(&self) -> oc_ai::credentials::integration::OAuthMethodInfo {
        self.info.clone()
    }

    async fn authorize(
        &self,
        answer: oc_ai::credentials::form::FormAnswer,
        scope: tokio_util::sync::CancellationToken,
    ) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::AuthorizeResult> {
        use oc_ai::credentials::integration::FlowError;
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let location = LocationRef::new(self.key.clone());
        let attempt = format!("oauth-{}", oc_schema::id::ascending("att"));
        let out = host
            .invoke(
                &location,
                &self.authorize,
                vec![Value::Object(answer)],
                Some(&attempt),
            )
            .await
            .map_err(flow_error)?;
        // The attempt's resources (loopback servers) close with its scope.
        {
            let (host, location, attempt, scope) = (
                host.clone(),
                location.clone(),
                attempt.clone(),
                scope.clone(),
            );
            tokio::spawn(async move {
                scope.cancelled().await;
                host.close_scope(&location, &attempt).await;
            });
        }
        let callback = out
            .get("callback")
            .and_then(oc_plugin::protocol::function_handle)
            .map(String::from)
            .ok_or_else(|| FlowError::new("OAuth authorization has no callback"))?;
        let url = out
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let instructions = out
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let expires_at = out.get("expiresAt").and_then(Value::as_u64);
        // An `auto` authorization may accept the redirect URL a user pasted (`submit`, #63315); a rejected paste keeps
        // its own error and the attempt waiting.
        let submit = match out
            .get("submit")
            .and_then(oc_plugin::protocol::function_handle)
        {
            Some(handle) if out.get("mode").and_then(Value::as_str) != Some("code") => {
                let (host, location, attempt, handle) = (
                    host.clone(),
                    location.clone(),
                    attempt.clone(),
                    handle.to_string(),
                );
                let submit: oc_ai::credentials::integration::SubmitFn =
                    Arc::new(move |pasted: String| {
                        let (host, location, attempt, handle) = (
                            host.clone(),
                            location.clone(),
                            attempt.clone(),
                            handle.clone(),
                        );
                        Box::pin(async move {
                            host.invoke(
                                &location,
                                &handle,
                                vec![Value::String(pasted)],
                                Some(&attempt),
                            )
                            .await
                            .map(|_| ())
                            .map_err(|e| flow_error(e).message)
                        })
                    });
                Some(submit)
            }
            _ => None,
        };
        let callback = if out.get("mode").and_then(Value::as_str) == Some("code") {
            oc_ai::credentials::OAuthCallback::Code(Box::new(move |code: String| {
                Box::pin(async move {
                    oauth_value(
                        host.invoke(
                            &location,
                            &callback,
                            vec![Value::String(code)],
                            Some(&attempt),
                        )
                        .await
                        .map_err(flow_error)?,
                    )
                })
            }))
        } else {
            oc_ai::credentials::OAuthCallback::Auto(Box::pin(async move {
                oauth_value(
                    host.invoke(&location, &callback, vec![], Some(&attempt))
                        .await
                        .map_err(flow_error)?,
                )
            }))
        };
        Ok(oc_ai::credentials::AuthorizeResult {
            url,
            instructions,
            expires_at,
            callback,
            submit,
        })
    }

    fn can_refresh(&self) -> bool {
        self.refresh.is_some()
    }

    async fn refresh(
        &self,
        value: oc_ai::credentials::OAuthValue,
    ) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::OAuthValue> {
        use oc_ai::credentials::integration::FlowError;
        let Some(handle) = &self.refresh else {
            return Ok(value);
        };
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let input = serde_json::to_value(value.into_value()).unwrap_or_default();
        oauth_value(
            host.invoke(
                &LocationRef::new(self.key.clone()),
                handle,
                vec![input],
                None,
            )
            .await
            .map_err(flow_error)?,
        )
    }

    fn can_revoke(&self) -> bool {
        self.revoke.is_some()
    }

    async fn revoke(
        &self,
        value: oc_ai::credentials::OAuthValue,
    ) -> oc_ai::credentials::integration::FlowResult<()> {
        use oc_ai::credentials::integration::FlowError;
        let Some(handle) = &self.revoke else {
            return Ok(());
        };
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let input = serde_json::to_value(value.into_value()).unwrap_or_default();
        host.invoke(
            &LocationRef::new(self.key.clone()),
            handle,
            vec![input],
            None,
        )
        .await
        .map(|_| ())
        .map_err(flow_error)
    }
}
