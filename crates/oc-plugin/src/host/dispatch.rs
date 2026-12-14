//! The [`PluginHost`] calls the core makes per location: loading, hooks, transforms, tools,
//! invocations, RPC, event fan-out and shutdown.

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::process::CallError;
use crate::protocol::LocationRef;

use super::{
    Decline, HookError, ListenFn, LoadRequest, LoadResult, PluginHost, ProgressFn, RpcFailure,
    SHUTDOWN_GRACE, ToolError, wire_cause,
};

impl PluginHost {
    /// (Re)activates a location's plugins (`PluginSupervisor.activate`). Starts the sidecar only
    /// when an operation needs a package/local plugin. Call again after config or watched-file
    /// changes; unchanged plugins stay active (prefix diff by id and revision).
    pub async fn load(&self, request: LoadRequest) -> LoadResult {
        self.inner.clone().load(request).await
    }

    /// Closes a location: runs plugin cleanups and forgets its registrations.
    pub async fn close_location(&self, location: &LocationRef) {
        let key = location.key();
        let in_sidecar = self.inner.locations.lock().get_mut(&key).map(|s| {
            // Stop replays; keep the reference so cleanups can still call the API.
            s.request = None;
            s.in_sidecar
        });
        if in_sidecar == Some(true)
            && let Some(sidecar) = self.inner.current()
        {
            let _ = sidecar
                .request("location.close", json!({ "location": key }))
                .await;
        }
        self.inner.locations.lock().remove(&key);
    }

    /// Whether any plugin registered `key` (`<domain>.<name>`) for this provider
    /// (`PluginHooks.has`: unscoped hooks always count).
    pub fn has_hook(&self, location: &LocationRef, key: &str, provider_id: Option<&str>) -> bool {
        self.inner
            .with(location, |s| {
                s.hooks.iter().any(|h| {
                    h.key == key
                        && (h.provider_id.is_none() || h.provider_id.as_deref() == provider_id)
                })
            })
            .unwrap_or(false)
    }

    /// Runs the plugin callbacks for a runtime hook in registration order and returns the mutated
    /// event. Returns `event` untouched (no IPC) when no plugin registered the hook.
    pub async fn trigger_hook(
        &self,
        location: &LocationRef,
        key: &str,
        event: Value,
    ) -> Result<Value, HookError> {
        let registered = self
            .inner
            .with(location, |s| s.hooks.iter().any(|h| h.key == key))
            .unwrap_or(false);
        if !registered {
            return Ok(event);
        }
        let Some(sidecar) = self.inner.current() else {
            return Ok(event);
        };
        let mut params = json!({ "location": location.key(), "key": key, "event": event });
        match sidecar.request_with("hook.trigger", &params).await {
            Ok(result) => Ok(result.get("event").cloned().unwrap_or(Value::Null)),
            Err(CallError::Remote(error))
                if error.kind.as_ref().map(|s| s.as_str()) == Some("tool.error") =>
            {
                Err(HookError::Tool {
                    cause: wire_cause(error.data.as_deref()).map(Box::new),
                    message: error.message,
                    metadata: error.metadata.map(|v| *v),
                })
            }
            Err(CallError::Remote(error))
                if Decline::from_wire(
                    error.kind.as_ref().map(|s| s.as_str()),
                    error.data.as_deref(),
                )
                .is_some() =>
            {
                Err(HookError::Declined(
                    Decline::from_wire(
                        error.kind.as_ref().map(|s| s.as_str()),
                        error.data.as_deref(),
                    )
                    .expect("the match guard checked from_wire returned Some"),
                ))
            }
            // The sidecar died while the hook ran: like a sidecar that is not running (above), no plugin hook
            // applies. Failing here would end the session's run over a crash that upstream (plugins in-process)
            // cannot have; the restarted sidecar serves the next call.
            Err(CallError::Closed(reason)) => {
                tracing::warn!(hook = key, reason = %reason, "plugin host unavailable; hook skipped");
                Ok(params["event"].take())
            }
            Err(error) => Err(HookError::Failed(error.to_string())),
        }
    }

    /// Domains that currently have plugin transforms.
    pub fn transform_domains(&self, location: &LocationRef) -> Vec<String> {
        self.inner
            .with(location, |s| s.domains.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Increments whenever plugin registrations of `domain` change; compare with a cached value to
    /// know when to rebuild.
    pub fn domain_revision(&self, location: &LocationRef, domain: &str) -> u64 {
        self.inner
            .with(location, |s| s.revisions.get(domain).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Applies every plugin transform of `domain` (registration order) to `value`, the domain value
    /// after the native transforms that run before plugins. Returns `value` unchanged (no IPC) when
    /// no plugin transforms the domain. See README "Transform values" for the shapes.
    pub async fn transform(
        &self,
        location: &LocationRef,
        domain: &str,
        value: Value,
    ) -> Result<Value, CallError> {
        Ok(self
            .transform_ref(location, domain, &value)
            .await?
            .unwrap_or(value))
    }

    /// [`PluginHost::transform`] of a borrowed value (serialized without a copy); `None` when no
    /// plugin transforms `domain` here (the value is unchanged).
    pub async fn transform_ref(
        &self,
        location: &LocationRef,
        domain: &str,
        value: &Value,
    ) -> Result<Option<Value>, CallError> {
        let active = self
            .inner
            .with(location, |s| s.domains.contains(domain))
            .unwrap_or(false);
        if !active {
            return Ok(None);
        }
        let Some(sidecar) = self.inner.current() else {
            return Ok(None);
        };
        #[derive(serde::Serialize)]
        struct Params<'a> {
            location: String,
            domain: &'a str,
            value: &'a Value,
        }
        let mut result = sidecar
            .request_with(
                "transform",
                &Params {
                    location: location.key(),
                    domain,
                    value,
                },
            )
            .await?;
        Ok(Some(
            result
                .get_mut("value")
                .map(Value::take)
                .unwrap_or(Value::Null),
        ))
    }

    /// [`PluginHost::transform_ref`] of a large input the sidecar keeps between calls (the catalog
    /// domains): the call names the input by `key` (a fingerprint of the value), and `value` is
    /// built and sent only when the sidecar does not hold that input (first call, changed input,
    /// restarted sidecar).
    pub async fn transform_keyed(
        &self,
        location: &LocationRef,
        domain: &str,
        key: u64,
        value: impl FnOnce() -> Value,
    ) -> Result<Option<Value>, CallError> {
        let active = self
            .inner
            .with(location, |s| s.domains.contains(domain))
            .unwrap_or(false);
        if !active {
            return Ok(None);
        }
        let Some(sidecar) = self.inner.current() else {
            return Ok(None);
        };
        let key = format!("{key:016x}");
        #[derive(serde::Serialize)]
        struct Params<'a> {
            location: String,
            domain: &'a str,
            key: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            value: Option<&'a Value>,
        }
        let named = Params {
            location: location.key(),
            domain,
            key: &key,
            value: None,
        };
        let mut result = match sidecar.request_with("transform", &named).await {
            Ok(result) => result,
            Err(CallError::Remote(error))
                if error.kind.as_ref().map(|s| s.as_str()) == Some("transform.input") =>
            {
                let value = value();
                sidecar
                    .request_with(
                        "transform",
                        &Params {
                            value: Some(&value),
                            ..named
                        },
                    )
                    .await?
            }
            Err(error) => return Err(error),
        };
        Ok(Some(
            result
                .get_mut("value")
                .map(Value::take)
                .unwrap_or(Value::Null),
        ))
    }

    /// Executes a plugin tool (`execute` handle of a tool entry with a `js:` handle) with
    /// upstream's runtime semantics: input decoded with the tool's schema, output encoded,
    /// content normalized. `context` is `{sessionID, agent, messageID, id}`; `progress` receives
    /// each `context.progress(metadata)` call. Hooks are not run here (the core runs
    /// `tool.execute.before/after` around it).
    ///
    /// With `listen`, the call can be stopped (2.3.0): the sidecar gives the tool a `cancel` (a Promise tool's
    /// `signal` once read) and reports through `listen` whether the tool is awaiting it; [`PluginHost::stop_tool`]
    /// completes it.
    pub async fn execute_tool(
        &self,
        location: &LocationRef,
        handle: &str,
        input: Value,
        context: Value,
        progress: Option<ProgressFn>,
    ) -> Result<Value, ToolError> {
        self.execute_tool_with(location, handle, input, context, progress, None)
            .await
    }

    pub async fn execute_tool_with(
        &self,
        location: &LocationRef,
        handle: &str,
        input: Value,
        mut context: Value,
        progress: Option<ProgressFn>,
        listen: Option<ListenFn>,
    ) -> Result<Value, ToolError> {
        let sidecar = self.inner.current().ok_or_else(|| ToolError {
            message: "Plugin host is not running".into(),
            metadata: None,
            tool_error: false,
            declined: None,
            cause: None,
        })?;
        let call = context
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let key = (location.key(), call);
        if let Some(progress) = progress {
            self.inner.progress.lock().insert(key.clone(), progress);
        }
        if let Some(listen) = listen {
            context["stop"] = Value::Bool(true);
            self.inner.listen.lock().insert(key.clone(), listen);
        }
        let result = sidecar
            .request("tool.execute", json!({ "location": location.key(), "handle": handle, "input": input, "context": context }))
            .await;
        self.inner.progress.lock().remove(&key);
        if let Some(listen) = self.inner.listen.lock().remove(&key) {
            listen(false);
        }
        result.map_err(|error| match error {
            CallError::Remote(e) => ToolError {
                tool_error: e.kind.as_ref().map(|s| s.as_str()) == Some("tool.error"),
                declined: Decline::from_wire(
                    e.kind.as_ref().map(|s| s.as_str()),
                    e.data.as_deref(),
                ),
                cause: wire_cause(e.data.as_deref())
                    .filter(|_| e.kind.as_ref().map(|s| s.as_str()) == Some("tool.error"))
                    .map(Box::new),
                message: e.message,
                metadata: e.metadata.map(|v| *v),
            },
            other => ToolError {
                message: other.to_string(),
                metadata: None,
                tool_error: false,
                declined: None,
                cause: None,
            },
        })
    }

    /// Asks a running plugin tool call that awaits its stop to stop (`tool.stop`).
    pub fn stop_tool(&self, location: &LocationRef, call: &str) {
        if let Some(sidecar) = self.inner.current() {
            sidecar.notify(
                "tool.stop",
                json!({ "location": location.key(), "id": call }),
            );
        }
    }

    /// Calls a plugin function handle (`js:...`) found in a transform value: command `execute`,
    /// websearch `execute`, vcs/worktree operations, integration `authorize`/`refresh`/`label` and
    /// the callbacks they return. Effects returned by the function are run; `scope` keeps their
    /// resources open across calls until [`PluginHost::close_scope`] (used for OAuth attempts).
    pub async fn invoke(
        &self,
        location: &LocationRef,
        handle: &str,
        args: Vec<Value>,
        scope: Option<&str>,
    ) -> Result<Value, CallError> {
        let sidecar = self
            .inner
            .current()
            .ok_or_else(|| CallError::Closed("not started".into()))?;
        let mut params = json!({ "location": location.key(), "handle": handle, "args": args });
        if let Some(scope) = scope {
            params["scope"] = Value::String(scope.into());
        }
        sidecar.request("invoke", params).await
    }

    pub async fn close_scope(&self, location: &LocationRef, scope: &str) {
        if let Some(sidecar) = self.inner.current() {
            let _ = sidecar
                .request(
                    "scope.close",
                    json!({ "location": location.key(), "scope": scope }),
                )
                .await;
        }
    }

    /// RPC ids registered by plugins in this location.
    pub fn rpc_ids(&self, location: &LocationRef) -> Vec<String> {
        self.inner
            .with(location, |s| s.rpc.clone())
            .unwrap_or_default()
    }

    /// `POST /api/rpc/:rpcID/:method` for a plugin RPC. Unknown ids fail with
    /// `rpc.unavailable` / `RPC is unavailable: <id>`.
    pub async fn rpc_call(
        &self,
        location: &LocationRef,
        rpc_id: &str,
        method: &str,
        input: Value,
    ) -> Result<Value, RpcFailure> {
        let unavailable = || RpcFailure {
            kind: "rpc.unavailable".into(),
            message: format!("RPC is unavailable: {rpc_id}"),
            data: None,
        };
        if !self.rpc_ids(location).iter().any(|id| id == rpc_id) {
            return Err(unavailable());
        }
        let Some(sidecar) = self.inner.current() else {
            return Err(unavailable());
        };
        match sidecar.request("rpc.call", json!({ "location": location.key(), "rpcID": rpc_id, "method": method, "input": input })).await {
            Ok(result) => Ok(result.get("output").cloned().unwrap_or(Value::Null)),
            Err(CallError::Remote(error)) => Err(RpcFailure { kind: error.kind.map(|k| *k).unwrap_or_else(|| "rpc.internal".into()), message: error.message, data: error.data.map(|d| *d) }),
            Err(CallError::Closed(_)) => Err(unavailable()),
        }
    }

    /// Whether any plugin subscribed to `ctx.event.subscribe()` (in any location).
    pub fn wants_events(&self) -> bool {
        self.inner.locations.lock().values().any(|s| s.interest > 0)
    }

    /// Forwards a bus event (wire JSON as sent on `/api/event`) for `ctx.event.subscribe()`. With
    /// a location, only that location's plugins see it. The sidecar filters to server and `rpc.*`
    /// events. No-op when no plugin subscribed.
    pub fn publish_event(&self, location: Option<&LocationRef>, event: &Value) {
        let wanted = match location {
            Some(location) => self
                .inner
                .with(location, |s| s.interest > 0)
                .unwrap_or(false),
            None => self.wants_events(),
        };
        if !wanted {
            return;
        }
        if let Some(sidecar) = self.inner.current() {
            sidecar.notify(
                "event",
                json!({ "location": location.map(|l| l.key()), "event": event }),
            );
        }
    }

    /// Last known plugin inventory of the location's package/local plugins (and failures).
    pub fn packages(&self, location: &LocationRef) -> Vec<Value> {
        self.inner
            .with(location, |s| s.inventory.clone())
            .unwrap_or_default()
    }

    /// Closes every location (running plugin cleanups) and stops the sidecar.
    pub async fn shutdown(&self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        self.inner.locations.lock().clear();
        let sidecar = self.inner.sidecar.lock().take();
        if let Some(sidecar) = sidecar {
            sidecar.shutdown(SHUTDOWN_GRACE).await;
        }
    }
}
