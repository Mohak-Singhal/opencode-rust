//! Plugin-supplied tools: edited native tools, plugin tools and their error mapping.

use super::super::Plugins;
use super::super::catalog::{codemode_overrides, metadata_of, options_from_json};
use async_trait::async_trait;
use oc_plugin::{ApiError, LocationRef};
use oc_schema::ToolContent;
use oc_tools::tool::{DefinitionContext, ToolOptions};
use oc_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

/// A native tool whose registration a plugin edited (description, schema or options) without
/// replacing its executor.
pub struct EditedTool {
    pub(super) inner: Arc<dyn Tool>,
    description: String,
    input: Value,
    output: Option<Value>,
    /// `Some` when the edited registration names its `freeform` encoding (`null` drops it); `None` keeps the
    /// native tool's.
    freeform: Option<Option<oc_schema::Freeform>>,
    options: ToolOptions,
}

impl EditedTool {
    pub(in super::super) fn new(inner: Arc<dyn Tool>, item: &Value) -> Self {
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
    pub(super) plugins: Weak<Plugins>,
    pub(super) key: String,
    pub(super) handle: String,
    pub(super) name: String,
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
    pub(in super::super) fn new(
        plugins: Weak<Plugins>,
        key: String,
        handle: String,
        item: &Value,
    ) -> Self {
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
pub(in super::super) fn native_tool_error(error: ToolError) -> ApiError {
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
