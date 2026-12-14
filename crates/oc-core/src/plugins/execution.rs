//! Calling plugin handles: VCS and worktree strategies, commands, and plugin tools.

use std::collections::HashMap;
use std::sync::Arc;

use oc_plugin::{ApiError, LocationRef};
use oc_tools::{Registry, Tool};
use serde_json::{Value, json};

use super::{NativeFn, Plugins, tool_handle};
use crate::plugins::adapters::{
    EditedTool, PluginStrategy, PluginTool, PluginVcs, native_tool_error, native_vcs,
    native_worktree,
};
use crate::plugins::catalog::{result_json, same_definition, tool_value};

impl Plugins {
    /// Calls a function handle: native (`rs:`) ones in process, plugin ones in the sidecar.
    pub(crate) async fn call_handle(
        &self,
        key: &str,
        handle: &str,
        args: Vec<Value>,
    ) -> Result<Value, oc_plugin::protocol::WireError> {
        let location = LocationRef::new(key.to_string());
        if !oc_plugin::protocol::is_plugin_handle(handle) {
            return self
                .invoke_native(&location, handle, args)
                .await
                .map_err(|e| {
                    let mut w = oc_plugin::protocol::WireError::new(e.message);
                    w.name = e.name.map(Box::new);
                    w.data = e.data.map(Box::new);
                    w
                });
        }
        let host = self
            .host
            .get()
            .ok_or_else(|| oc_plugin::protocol::WireError::new("Plugin host is not running"))?;
        host.invoke(&location, handle, args, None)
            .await
            .map_err(|e| match e {
                oc_plugin::CallError::Remote(w) => *w,
                other => oc_plugin::protocol::WireError::new(other.to_string()),
            })
    }

    /// Location `key`'s VCS registry (`core/src/vcs.ts` State): the built-in providers (`pre`),
    /// then plugin `vcs` transforms. `vcs` is the location's detected VCS type.
    pub async fn vcs(&self, key: &str, vcs: Option<&str>) -> crate::vcs::Registry {
        let mut native = crate::vcs::Registry::native(vcs);
        native.providers.retain(|provider| {
            self.builtin_enabled(key, &format!("opencode.vcs.{}", provider.id()))
        });
        if !self.transforms(key, "vcs") {
            return native;
        }
        let mut providers = Vec::new();
        for provider in &native.providers {
            let id = provider.id().to_string();
            let mut entry = json!({ "id": id, "name": provider.name() });
            let ops = ["init", "info", "base", "branches", "status", "diff"];
            for op in ops {
                if (op == "init" && !provider.has_init()) || (op == "base" && !provider.has_base())
                {
                    continue;
                }
                let handle = format!("rs:vcs.{id}.{op}");
                let provider = provider.clone();
                let f: NativeFn = Arc::new(move |args: Vec<Value>| {
                    let provider = provider.clone();
                    Box::pin(async move {
                        native_vcs(
                            provider.as_ref(),
                            op,
                            args.into_iter().next().unwrap_or(Value::Null),
                        )
                        .await
                    })
                });
                self.register_native(key, handle.clone(), f);
                entry[op] = json!({ "$fn": handle });
            }
            providers.push(entry);
        }
        let out = self
            .transform(key, "vcs", json!({ "providers": providers }))
            .await;
        let mut registry = crate::vcs::Registry {
            providers: Vec::new(),
            selection: out
                .get("selection")
                .and_then(Value::as_str)
                .map(String::from),
        };
        for entry in out
            .get("providers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let handle = |op: &str| {
                entry
                    .get(op)
                    .and_then(oc_plugin::protocol::function_handle)
                    .map(String::from)
            };
            let (Some(info), Some(branches), Some(status), Some(diff)) = (
                handle("info"),
                handle("branches"),
                handle("status"),
                handle("diff"),
            ) else {
                continue;
            };
            // An untouched built-in keeps its native implementation.
            let untouched = native.get(id).filter(|n| {
                entry.get("name").and_then(Value::as_str) == Some(n.name())
                    && ["init", "info", "base", "branches", "status", "diff"]
                        .iter()
                        .all(|op| {
                            handle(op)
                                == ((*op != "init" || n.has_init())
                                    && (*op != "base" || n.has_base()))
                                .then(|| format!("rs:vcs.{id}.{op}"))
                        })
            });
            let provider: Arc<dyn crate::vcs::Provider> = match untouched {
                Some(native) => native,
                None => Arc::new(PluginVcs {
                    plugins: self.me.clone(),
                    key: key.to_string(),
                    id: id.to_string(),
                    name: entry
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    init: handle("init"),
                    info,
                    base: handle("base"),
                    branches,
                    status,
                    diff,
                }),
            };
            registry.providers.push(provider);
        }
        registry
    }

    /// Location `key`'s worktree strategies (`core/src/worktree/strategies.ts` State): the git
    /// strategy, then plugin `worktree` transforms (an added strategy becomes the selected one).
    pub async fn worktree_strategies(&self, key: &str) -> crate::worktree::Strategies {
        let native = crate::worktree::Strategies::default();
        if !self.transforms(key, "worktree") {
            return native;
        }
        let mut strategies = Vec::new();
        for strategy in &native.strategies {
            let id = strategy.id().to_string();
            let mut entry = json!({ "id": id });
            for op in ["create", "remove", "list"] {
                let handle = format!("rs:worktree.{id}.{op}");
                let strategy = strategy.clone();
                let f: NativeFn = Arc::new(move |args: Vec<Value>| {
                    let strategy = strategy.clone();
                    Box::pin(async move {
                        native_worktree(
                            strategy.as_ref(),
                            op,
                            args.into_iter().next().unwrap_or(Value::Null),
                        )
                        .await
                    })
                });
                self.register_native(key, handle.clone(), f);
                entry[op] = json!({ "$fn": handle });
            }
            strategies.push(entry);
        }
        let out = self
            .transform(
                key,
                "worktree",
                json!({ "strategies": strategies, "selected": native.selected }),
            )
            .await;
        let mut result = crate::worktree::Strategies {
            strategies: Vec::new(),
            selected: out
                .get("selected")
                .and_then(Value::as_str)
                .unwrap_or(&native.selected)
                .to_string(),
        };
        for entry in out
            .get("strategies")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let handle = |op: &str| {
                entry
                    .get(op)
                    .and_then(oc_plugin::protocol::function_handle)
                    .map(String::from)
            };
            let (Some(create), Some(remove), Some(list)) =
                (handle("create"), handle("remove"), handle("list"))
            else {
                continue;
            };
            let untouched = native.strategies.iter().find(|n| {
                n.id() == id
                    && [("create", &create), ("remove", &remove), ("list", &list)]
                        .iter()
                        .all(|(op, h)| **h == format!("rs:worktree.{id}.{op}"))
            });
            let strategy: Arc<dyn crate::worktree::Strategy> = match untouched {
                Some(native) => native.clone(),
                None => Arc::new(PluginStrategy {
                    plugins: self.me.clone(),
                    key: key.to_string(),
                    id: id.to_string(),
                    create,
                    remove,
                    list,
                }),
            };
            result.strategies.push(strategy);
        }
        result
    }

    /// Executes a plugin command handle (`Command.execute`).
    pub async fn execute_command(
        &self,
        key: &str,
        handle: &str,
        invocation: Value,
    ) -> Result<(), String> {
        let host = self
            .host
            .get()
            .ok_or_else(|| "Plugin host is not running".to_string())?;
        host.invoke(
            &LocationRef::new(key.to_string()),
            handle,
            vec![invocation],
            None,
        )
        .await
        .map(|_| ())
        .map_err(|e| match e {
            oc_plugin::CallError::Remote(e) => e.message,
            other => other.to_string(),
        })
    }

    /// Tools: the native registry (built-ins and MCP tools, upstream's `pre` registrations) →
    /// plugins. Plugin tools execute in the sidecar; native tools a plugin edited keep their
    /// executor.
    pub async fn tools(&self, key: &str, registry: Registry) -> Registry {
        let Some(host) = self.host.get() else {
            return registry;
        };
        let location = LocationRef::new(key.to_string());
        if !host
            .transform_domains(&location)
            .iter()
            .any(|d| d == "tool")
        {
            return registry;
        }
        let value = tool_value(&registry);
        // Native executors a plugin may call back (`rs:tool.<id>`).
        let me = self.me.clone();
        for (id, tool) in registry.list() {
            let me = me.clone();
            let name = id.clone();
            let f: NativeFn = Arc::new(move |args: Vec<Value>| {
                let me = me.clone();
                let tool = tool.clone();
                let name = name.clone();
                Box::pin(async move {
                    let plugins = me
                        .upgrade()
                        .ok_or_else(|| ApiError::new("plugin host is shutting down"))?;
                    let input = args.first().cloned().unwrap_or(Value::Null);
                    let call = args
                        .get(1)
                        .and_then(|c| c.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let ctx = plugins.inflight.lock().get(&call).cloned().ok_or_else(|| {
                        ApiError::new(format!("Tool call context is unavailable: {name}"))
                    })?;
                    match oc_tools::registry::run(tool.as_ref(), &name, input, ctx).await {
                        Ok(result) => Ok(result_json(&result)),
                        Err(error) => Err(native_tool_error(error)),
                    }
                })
            });
            self.register_native(key, tool_handle(&id), f);
        }
        let out = self.transform(key, "tool", value.clone()).await;
        let native: HashMap<String, Arc<dyn Tool>> = registry.list().into_iter().collect();
        let sent: HashMap<String, Value> = value["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| Some((t.get("id")?.as_str()?.to_string(), t.clone())))
                    .collect()
            })
            .unwrap_or_default();
        let mut next = Registry::new();
        for namespace in out
            .get("namespaces")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (Some(name), Some(description)) = (
                namespace.get("name").and_then(Value::as_str),
                namespace.get("description").and_then(Value::as_str),
            ) else {
                continue;
            };
            let _ = next.namespace(oc_tools::tool::Namespace {
                name: name.into(),
                description: description.into(),
            });
        }
        for item in out
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if item.get("id").and_then(Value::as_str).is_none() {
                continue;
            }
            let handle = item
                .get("execute")
                .and_then(oc_plugin::protocol::function_handle)
                .unwrap_or_default()
                .to_string();
            let tool: Arc<dyn Tool> = if !oc_plugin::protocol::is_plugin_handle(&handle)
                && let Some(original) = handle.strip_prefix("rs:tool.").and_then(|n| native.get(n))
            {
                let before = handle.strip_prefix("rs:tool.").and_then(|n| sent.get(n));
                if before.is_some_and(|b| same_definition(b, &item)) {
                    original.clone()
                } else {
                    Arc::new(EditedTool::new(original.clone(), &item))
                }
            } else {
                Arc::new(PluginTool::new(
                    self.me.clone(),
                    key.to_string(),
                    handle,
                    &item,
                ))
            };
            let _ = next.add(tool);
        }
        next
    }

    /// `tool.list`: the current tool domain value of a location.
    pub async fn tool_list(&self, key: &str) -> Value {
        let source = self.tool_source.read().clone();
        match source {
            Some(source) => source
                .tool_value(key.to_string())
                .await
                .unwrap_or_else(|| json!({ "tools": [], "namespaces": [] })),
            None => json!({ "tools": [], "namespaces": [] }),
        }
    }

    /// The server database.
    pub fn db(&self) -> &oc_storage::Database {
        &self.db
    }
}
