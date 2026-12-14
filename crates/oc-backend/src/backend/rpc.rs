//! The generic `rpc.call` endpoint.

use oc_server::generated::{RpcCallRequest, RpcOutput};
use oc_server::{ApiError, RequestContext};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::from_json;

impl Engine {
    pub(super) async fn rpc_call_inherent(
        &self,
        ctx: &RequestContext,
        req: RpcCallRequest,
    ) -> Result<RpcOutput, ApiError> {
        let (loc, booted) = self.locations.get_booting(&ctx.location.directory).await?;
        // `Rpc.call` (server/src/handlers/rpc.ts); 2.2.7 no longer waits for the location's plugins. A call that
        // boots the location runs before its built-in plugins activated and registered their RPCs
        // (core/src/rpc.ts: no registration, `rpc.unavailable`).
        let builtin = req.rpc_id == oc_core::goal::RPC_ID || req.rpc_id == oc_core::browser::RPC_ID;
        if booted && builtin {
            return Err(ApiError::rpc(
                "rpc.unavailable".to_string(),
                format!("RPC is unavailable: {}", req.rpc_id),
                None,
            ));
        }
        let location = oc_plugin::LocationRef::new(loc.key.clone());
        let input = req
            .body
            .input
            .clone()
            .map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            .unwrap_or(Value::Null);
        // The built-in goal plugin's RPC: its `get` answers `{"output": null}` for a session without a goal.
        if req.rpc_id == oc_core::goal::RPC_ID
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::goal::PLUGIN_ID)
        {
            return match oc_core::goal::rpc(&self.app.db, &req.method, &input) {
                // Built directly: decoding would turn a `null` output into an absent one.
                Ok(output) => Ok(RpcOutput {
                    output: Some(output),
                }),
                Err((kind, message)) if kind == "rpc.internal" => {
                    Err(ApiError::rpc_internal(kind, message))
                }
                Err((kind, message)) => Err(ApiError::rpc(kind, message, None)),
            };
        }
        // The built-in browser plugin's RPC. `attach` stays pending while the desktop is attached; the
        // request going away (the desktop disconnecting) drops this future, which detaches it.
        if req.rpc_id == oc_core::browser::RPC_ID
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::browser::PLUGIN_ID)
        {
            let at = oc_schema::types::LocationRef {
                directory: loc.key.clone(),
                workspace_id: ctx.location.workspace_id.clone(),
            };
            let tunnel_enabled = oc_config::flag::resolve(
                &loc.location.entries,
                oc_util::version::CHANNEL,
                std::env::var("OPENCODE_FLAGS").ok().as_deref(),
            )
            .get("browser_stream_tunnel")
            .is_some_and(|flag| flag.enabled);
            return match self
                .app
                .plugins
                .browsers
                .call_with_tunnel_flag(
                    &loc.key,
                    &at,
                    &req.method,
                    input,
                    Some(&oc_server::validate::schema_issue),
                    tunnel_enabled,
                )
                .await
            {
                Ok(Value::Null) => from_json(json!({})),
                Ok(output) => from_json(json!({ "output": output })),
                Err(f) => Err(ApiError::rpc(f.kind, f.message, f.data)),
            };
        }
        let result = match self.app.plugins.host() {
            Some(host) => {
                host.rpc_call(&location, &req.rpc_id, &req.method, input)
                    .await
            }
            None => Err(oc_plugin::RpcFailure {
                kind: "rpc.unavailable".into(),
                message: format!("RPC is unavailable: {}", req.rpc_id),
                data: None,
            }),
        };
        match result {
            Ok(Value::Null) => from_json(json!({})),
            Ok(output) => from_json(json!({ "output": output })),
            Err(f) if f.kind == "rpc.invalid_output" || f.kind == "rpc.internal" => {
                Err(ApiError::rpc_internal(f.kind, f.message))
            }
            Err(f) => Err(ApiError::rpc(f.kind, f.message, f.data)),
        }
    }
}
