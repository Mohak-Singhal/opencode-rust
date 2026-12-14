//! CodeMode exposure as the `execute` tool, its catalog instructions, and the `fetch` extension
//! (`core/src/codemode/{tool,catalog,instructions,fetch}.ts`). The interpreter lives in `oc-codemode`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use futures::future::BoxFuture;
use oc_codemode::catalog::{self, Summary};
use oc_codemode::codemode::{
    CodeMode, CompatibilityProfile, ExecResult, ExecutionBackend, ExecutionLimits,
};
use oc_codemode::execute_tool::{self, ExecuteFile, ProgressRows};
use oc_codemode::host::{
    CallResult, Extension, ExtensionInvocation, Host, HostValue, Json, ToolCallError,
    ToolInvocation,
};
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use oc_codemode::tool_schema::ToolSchema;
use oc_schema::{Metadata, ToolContent};
use oc_tools::host::PermissionError;
use oc_tools::registry::{ExecuteHooks, NoHooks, execute_tool as run_tool};
use oc_tools::tool::{DefinitionContext, normalized_name};
use oc_tools::{Snapshot, Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::instructions::{Read, Source};

#[path = "codemode_repl.rs"]
pub mod codemode_repl;

mod check;
mod execute;
mod fetch;

pub use check::check;
pub use execute::{ExecuteEnv, execute, execute_env, execute_in, execute_with};
use execute::{ToolList, ToolListItem, renamed, result_value};
use fetch::{fetch_authorize, fetch_redirect_check, opencode_api_authorize, opencode_api_fetch};

pub const KEY: &str = "core/codemode";

/// The `execute` tool definition, when CodeMode is not wholly disabled.
pub fn execute_definition(snapshot: &Snapshot) -> Option<ToolDefinition> {
    execute_definition_for(snapshot, false, false)
}

/// Model-facing `execute` with the full-mode schema and description only when enabled.
pub fn execute_definition_for(
    snapshot: &Snapshot,
    full: bool,
    repl: bool,
) -> Option<ToolDefinition> {
    if !snapshot.execute_enabled {
        return None;
    }
    Some(
        ToolDefinition::new(
            execute_tool::NAME,
            execute_tool::description_mode(full, full, full && repl),
            if full {
                execute_tool::full_input_schema()
            } else {
                execute_tool::input_schema()
            },
        )
        .with_freeform(Some(oc_schema::Freeform::Text { field: None }))
        .with_output(Some(output_schema())),
    )
}

/// JSON Schema of `ExecuteOutput`.
fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "output": { "type": "string" },
            "toolCalls": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "tool": { "type": "string" },
                        "status": { "type": "string", "enum": ["running", "completed", "error"] },
                        "input": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Json" } }
                    },
                    "required": ["tool", "status"],
                    "additionalProperties": false
                }
            },
            "error": { "type": "boolean", "enum": [true] },
            "files": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "data": { "type": "string" },
                        "mime": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "required": ["data", "mime"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["output", "toolCalls", "files"],
        "additionalProperties": false
    })
}

/// `qualifiedName(registration)`: `<namespace>.<normalized name>` or the normalized name.
pub(crate) fn qualified_name(tool: &dyn Tool) -> String {
    let normalized = normalized_name(tool.name());
    match tool.options().namespace {
        None => normalized,
        Some(ns) => format!("{ns}.{normalized}"),
    }
}

/// `CodeModeTool.find(inventory, name)`: the snapshot's Code Mode tool with registry ID `name`, else the one whose
/// path is `name`.
pub(crate) fn find(snapshot: &Snapshot, name: &str) -> Option<(String, Arc<dyn Tool>)> {
    snapshot
        .codemode
        .iter()
        .find(|(id, _)| id == name)
        .or_else(|| {
            snapshot
                .codemode
                .iter()
                .find(|(_, tool)| qualified_name(tool.as_ref()) == name)
        })
        .cloned()
}

#[derive(Default)]
struct Node {
    tool: Option<(String, Arc<dyn Tool>)>,
    namespace: Option<String>,
    children: Vec<(String, Node)>,
}

fn node<'a>(root: &'a mut Node, path: &str) -> &'a mut Node {
    let mut current = root;
    for name in path.split('.') {
        let index = match current.children.iter().position(|(n, _)| n == name) {
            Some(i) => i,
            None => {
                current.children.push((name.to_string(), Node::default()));
                current.children.len() - 1
            }
        };
        current = &mut current.children[index].1;
    }
    current
}

/// The CodeMode tool tree of a snapshot (core's `runtime()`): namespaces first, then tools at their qualified paths.
fn entries(snapshot: &Snapshot) -> Vec<ToolEntry> {
    let mut root = Node::default();
    for namespace in &snapshot.namespaces {
        node(&mut root, &namespace.name).namespace = Some(namespace.description.clone());
    }
    for (name, tool) in &snapshot.codemode {
        node(&mut root, &qualified_name(tool.as_ref())).tool = Some((name.clone(), tool.clone()));
    }
    fn walk(node: &Node, path: &mut Vec<String>, out: &mut Vec<ToolEntry>) {
        if let Some(description) = &node.namespace {
            out.push(ToolEntry::Namespace {
                path: path.join("."),
                description: Some(description.clone()),
            });
        }
        if let Some((_, tool)) = &node.tool {
            let definition = tool
                .codemode_definition()
                .unwrap_or_else(|| tool.definition(&DefinitionContext::default()));
            out.push(ToolEntry::Tool(Box::new(ToolDef {
                path: path.join("."),
                description: definition.description,
                input: ToolSchema::Json(definition.input_schema),
                freeform: definition.freeform.is_some(),
                // Without a declared output the value is the joined text or null. JSON Schema, which Code Mode renders
                // but does not check: a plugin may have renamed the call to a tool with another output (#64333).
                output: Some(ToolSchema::Json(
                    definition
                        .output_schema
                        .unwrap_or_else(|| json!({ "type": ["string", "null"] })),
                )),
                idempotent: false,
            })));
        }
        for (name, child) in &node.children {
            path.push(name.clone());
            walk(child, path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(&root, &mut Vec::new(), &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn runtime(
    snapshot: &Snapshot,
    host: Arc<dyn Host>,
    checks: Option<(oc_codemode::web::Authorize, oc_codemode::web::CheckRedirect)>,
    path: Option<String>,
    opencode_authorize: Option<oc_codemode::web::Authorize>,
    opencode_fetch: Option<oc_codemode::web::ApiFetch>,
    bun: Option<Arc<dyn Extension>>,
    agents: Option<Arc<dyn Extension>>,
) -> CodeMode {
    let (authorize, redirect) = checks.unzip();
    let client = Arc::new(oc_codemode::web::ReqwestClient::manual());
    // A session's `opencode://` request: the local-only flag gates only the in-process router dispatch; the shell
    // permission assertion still runs before either dispatch or the release/disabled refusal.
    let refusal = opencode_fetch
        .is_none()
        .then(|| oc_codemode::web::OPENCODE_DISABLED.to_string());
    let mut extensions = vec![oc_codemode::web::extension_api_with_api(
        client,
        authorize,
        redirect,
        refusal,
        opencode_authorize,
        opencode_fetch,
    )];
    // `codemode/path.ts` (2.3.1 #64476): with `full_codemode`, the host's `path` module, `resolve` and `relative`
    // starting from the session's directory. Its calls show no progress rows (only `fetch`'s do).
    extensions.extend(path.map(oc_codemode::path::extension));
    extensions.extend(bun);
    extensions.extend(agents);
    let runtime = CodeMode::new(
        entries(snapshot),
        host,
        extensions,
        ExecutionLimits::default(),
    )
    .expect("CodeMode tool names are validated at registration")
    .with_compatibility_profile(CompatibilityProfile::OpenCodeV242);
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    let runtime = if std::env::var_os("OPENCODE_RS_CODEMODE_BACKEND").is_some_and(|value| value == "bun") {
        runtime.with_execution_backend(oc_codemode::codemode::ExecutionBackend::BunCodeMode)
    } else {
        runtime
    };
    runtime
}

/// Ends an execution with a defect (a declined permission) the way upstream's `Effect.die` does: the program
/// stops and the `execute` call fails with the defect instead of a result.
#[derive(Clone, Default)]
struct Stopper {
    defect: Arc<Mutex<Option<ToolError>>>,
    token: tokio_util::sync::CancellationToken,
}

impl Stopper {
    fn stop(&self, error: ToolError) {
        self.defect.lock().unwrap().get_or_insert(error);
        self.token.cancel();
    }
}

/// Host used only to render the catalog (no tool may run).
struct CatalogOnly;

impl Host for CatalogOnly {
    fn call(
        &self,
        _path: &str,
        _input: Option<Json>,
    ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        Box::pin(async { Err(ToolCallError::failure("Execute context is unavailable")) })
    }
}

/// The catalog inventory of a snapshot (core's `CodeModeTool.catalog`).
pub fn catalog_inventory(snapshot: &Snapshot) -> Vec<catalog::CatalogEntry> {
    let pinned: HashSet<String> = snapshot
        .codemode
        .iter()
        .filter(|(_, tool)| tool.options().pinned)
        .map(|(_, tool)| qualified_name(tool.as_ref()))
        .collect();
    let namespaces: Vec<(String, Option<String>)> = snapshot
        .namespaces
        .iter()
        .map(|n| (n.name.clone(), Some(n.description.clone())))
        .collect();
    let descriptions = runtime(
        snapshot,
        Arc::new(CatalogOnly),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .catalog();
    catalog::inventory(&descriptions, &namespaces, &pinned)
}

/// The summarized catalog advertised for a snapshot, or `None` when `execute` is wholly disabled.
pub fn catalog_summary(snapshot: &Snapshot) -> Option<Summary> {
    if !snapshot.execute_enabled {
        return None;
    }
    Some(catalog::summarize(&catalog_inventory(snapshot), None))
}

/// The `core/codemode` instruction source (`CodeModeInstructions.make`).
pub fn instruction_source(snapshot: &Snapshot) -> Source {
    let inventory = snapshot
        .execute_enabled
        .then(|| catalog_inventory(snapshot));
    let read = match &inventory {
        Some(inventory) => Read::Value(
            serde_json::to_value(catalog::summarize(inventory, None)).unwrap_or(Value::Null),
        ),
        None => Read::Removed,
    };
    // Rendered once, against the inventory that produced `current`, and stored with the update.
    type LookupFn = dyn Fn(&str) -> Option<catalog::Listing> + Send + Sync;
    let lookup: Box<LookupFn> = match &inventory {
        Some(inventory) => Box::new(catalog::lookup(inventory)),
        None => Box::new(|_| None),
    };
    let parse = |v: &Value| serde_json::from_value::<Summary>(v.clone()).ok();
    Source {
        key: KEY.into(),
        read,
        initial: Box::new(move |v| Some(catalog::render(&parse(v)?))),
        // A previous value that no longer decodes (a 2.2.5 summary) restates the whole catalog; an update that names
        // nothing new is still committed, without a message.
        changed: Box::new(move |previous, current| {
            let after = parse(current)?;
            match parse(previous) {
                None => Some(catalog::render(&after)),
                Some(before) => catalog::update(&before, &after, &lookup),
            }
        }),
        removed: Box::new(|_| Some(catalog::REMOVED_CATALOG.into())),
    }
}

/// The `execute` tool over a request snapshot, so it runs through the same hooks and normalization as direct tools.
/// The flag is `full_codemode`, which gives programs the `path` global for the call's directory.
pub struct ExecuteTool {
    pub snapshot: Snapshot,
    pub hooks: Arc<dyn ExecuteHooks>,
    pub full: bool,
    pub repl: bool,
    pub env: Option<ExecuteEnv>,
}

impl ExecuteTool {
    pub fn new(snapshot: Snapshot, hooks: Arc<dyn ExecuteHooks>, full: bool) -> ExecuteTool {
        ExecuteTool {
            snapshot,
            hooks,
            full,
            repl: false,
            env: None,
        }
    }
}

#[async_trait::async_trait]
impl Tool for ExecuteTool {
    fn name(&self) -> &str {
        execute_tool::NAME
    }
    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        execute_definition_for(&self.snapshot, self.full, self.repl).unwrap_or_else(|| {
            ToolDefinition::new(
                execute_tool::NAME,
                execute_tool::DESCRIPTION,
                execute_tool::input_schema(),
            )
        })
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let path = self
            .full
            .then(|| ctx.directory.to_string_lossy().into_owned());
        let env = self.env.clone().filter(|_| self.repl);
        execute_env(&self.snapshot, input, ctx, self.hooks.clone(), path, env).await
    }
}
