//! Browser calls: issuing requests to an instance, handling its replies and attaching sessions.

use super::codec::{decode_result, encode_command, input_issue};
use super::failure::{BrowserResult, RpcFailure};
use super::handle::{AttachRelease, Handle, Instance, RequestGuard};
use super::machine::{ConnectionState, Event, Outcome};
use super::{Browsers, RPC_ID, SCHEMAS, SchemaCheck, files, input_schema, machine, schema};
use oc_schema::types::{Effect, LocationRef, PermissionRule};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

/// The attachment and tab a tool call targets.
pub(crate) struct Target {
    pub(super) instance: Arc<Instance>,
    pub(super) session: String,
    pub(super) connection: String,
    pub(super) tab: Option<Value>,
}

/// The browser tools and their skill, which an attachment allows together.
pub(crate) fn access(effect: Effect) -> [PermissionRule; 2] {
    let rule = |action: &str, resource: &str| PermissionRule {
        action: action.into(),
        resource: resource.into(),
        effect,
    };
    [rule("browser", "*"), rule("skill", "browser")]
}

impl Browsers {
    /// `Rpc.call("experimental.browser", method, input)` at a location (`key` is its canonical
    /// directory). Answers `Value::Null` for `void` outputs. `check` validates the input and returns the
    /// first issue (the HTTP route passes the server's Effect-compatible checker); without one the input is
    /// checked with the tool validator, whose messages differ for some unions.
    pub async fn call(
        self: &Arc<Self>,
        key: &str,
        location: &LocationRef,
        method: &str,
        input: Value,
        check: Option<&SchemaCheck>,
    ) -> Result<Value, RpcFailure> {
        self.call_with_tunnel_flag(key, location, method, input, check, false)
            .await
    }

    /// Browser RPC entry used after resolving the per-location `browser_stream_tunnel` flag.
    pub async fn call_with_tunnel_flag(
        self: &Arc<Self>,
        key: &str,
        location: &LocationRef,
        method: &str,
        input: Value,
        check: Option<&SchemaCheck>,
        tunnel_enabled: bool,
    ) -> Result<Value, RpcFailure> {
        let Some(schema) = input_schema(method) else {
            return Err(RpcFailure::system(
                "rpc.method_not_found",
                format!("Unknown RPC method: {RPC_ID}.{method}"),
            ));
        };
        let issue = match check {
            Some(check) => check(schema, &input),
            None => input_issue(schema, &input),
        };
        if let Some(message) = issue {
            return Err(RpcFailure::system("rpc.invalid_input", message));
        }
        let input = schema::js_numbers(input);
        let instance = self.instance(key, location);
        instance
            .stream_tunnel_enabled
            .store(tunnel_enabled, Ordering::SeqCst);
        let closed = instance.closed.clone();
        let handler = self.handle(&instance, method, &input, tunnel_enabled);
        // A long-lived call releases its location when the routing cache invalidates it.
        tokio::select! {
            biased;
            _ = closed.cancelled() => Err(RpcFailure::rpc_unavailable()),
            result = handler => result,
        }
    }

    pub(super) async fn handle(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        method: &str,
        input: &Value,
        tunnel_enabled: bool,
    ) -> Result<Value, RpcFailure> {
        let session = input["sessionID"].as_str().unwrap_or_default().to_string();
        let connection = input["connectionID"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        match method {
            "attach" => self.attach(instance, &session, &connection).await,
            "tunnel.ticket" => {
                self.tunnel_ticket(instance, input, tunnel_enabled, session, connection)
            }
            "tunnel.grant" => {
                self.tunnel_grant(instance, input, tunnel_enabled, &session, &connection)
                    .await
            }
            "state" => self.state_update(instance, input, session, connection),
            "command" => {
                let request = input["requestID"].as_str().unwrap_or_default();
                machine::select_pending_command(
                    &instance.machine.lock(),
                    &session,
                    &connection,
                    request,
                )
                .ok_or_else(|| RpcFailure::unavailable("Browser request is no longer available."))
            }
            "result" => self.request_result(instance, input, session, connection),
            "tunnel.open" | "tunnel.read" | "tunnel.write" | "tunnel.close" => {
                self.tunnel_io(instance, method, input, &session, &connection)
                    .await
            }
            _ => Err(RpcFailure::system(
                "rpc.method_not_found",
                format!("Unknown RPC method: {RPC_ID}.{method}"),
            )),
        }
    }

    pub(super) fn state_update(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        input: &Value,
        session: String,
        connection: String,
    ) -> Result<Value, RpcFailure> {
        let state = schema::decode(
            &SCHEMAS["rpc"]["state"]["$defs"]["Browser.State"],
            &input["state"],
        )
        .unwrap_or(json!({ "tabs": [], "focusedTabID": null }));
        let mut machine = instance.machine.lock();
        if !machine::is_attached_connection(&machine, &session, &connection) {
            return Err(RpcFailure::unavailable("Browser is unavailable."));
        }
        self.step(
            instance,
            &mut machine,
            Event::StateUpdated {
                session,
                connection,
                state,
            },
        );
        Ok(Value::Null)
    }

    pub(super) fn request_result(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        input: &Value,
        session: String,
        connection: String,
    ) -> Result<Value, RpcFailure> {
        let request = input["requestID"].as_str().unwrap_or_default().to_string();
        let outcome = &input["outcome"];
        // The outcome decodes with the input, before the handler runs.
        let outcome = if outcome["type"] == "failure" {
            Err(format!(
                "[browser.{}] {}",
                outcome["code"].as_str().unwrap_or_default(),
                outcome["message"].as_str().unwrap_or_default()
            ))
        } else {
            Ok(decode_result(&outcome["result"])
                .map_err(|m| RpcFailure::system("rpc.invalid_input", m))?)
        };
        let mut machine = instance.machine.lock();
        if !machine::is_attached_connection(&machine, &session, &connection) {
            return Err(RpcFailure::unavailable("Browser is unavailable."));
        }
        self.step(
            instance,
            &mut machine,
            Event::RequestSettled {
                session,
                connection,
                request,
                outcome,
            },
        );
        Ok(Value::Null)
    }

    pub(super) async fn attach(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        session_id: &str,
        connection: &str,
    ) -> Result<Value, RpcFailure> {
        let session = self
            .sessions
            .get(session_id)
            .map_err(|_| RpcFailure::unavailable("Session not found."))?;
        if crate::location::canonical_directory(&session.location.directory) != instance.key {
            return Err(RpcFailure::unavailable(
                "Session belongs to another location.",
            ));
        }
        let (attempt, handle) = {
            let mut machine = instance.machine.lock();
            if machine.disposed {
                return Err(RpcFailure::unavailable("Browser is unavailable."));
            }
            let attempt = machine.next_attempt;
            let handle = Arc::new(Handle::new());
            instance.attachments.lock().insert(attempt, handle.clone());
            let event = Event::AttachStarted {
                session: session_id.to_string(),
                attempt,
                connection: connection.to_string(),
            };
            self.step(instance, &mut machine, event);
            (attempt, handle)
        };
        // However the call ends (the desktop went away, or the attachment closed), the machine hears of it.
        let _release = AttachRelease {
            browsers: self.clone(),
            instance: instance.clone(),
            session: session_id.to_string(),
            attempt,
        };
        match handle.ended().await {
            Outcome::Closed => Ok(json!("closed")),
            Outcome::Replaced => Ok(json!("replaced")),
            Outcome::Unavailable => Err(RpcFailure::unavailable(
                "Browser permissions could not be granted.",
            )),
        }
    }

    /// `connection.target(sessionID, action)`: the session's attachment and the action's tab.
    pub(crate) fn target(
        &self,
        key: &str,
        session_id: &str,
        action: &Value,
    ) -> Result<Target, oc_tools::ToolError> {
        let instance = self.instances.lock().get(key).cloned();
        let selected = match &instance {
            Some(instance) => machine::select_target(&instance.machine.lock(), session_id, action),
            None => machine::select_target(&ConnectionState::default(), session_id, action),
        };
        let (connection, tab) = selected.map_err(oc_tools::ToolError::new)?;
        let instance = instance.expect("an attached session has an instance");
        Ok(Target {
            instance,
            session: session_id.to_string(),
            connection,
            tab,
        })
    }

    /// `request(...)`: announces the command and waits for the machine to settle it (a result, the attachment's
    /// end, the timeout). Requests go to the attachment the target selected; one that closed meanwhile runs nothing.
    pub(crate) async fn request(
        self: &Arc<Self>,
        target: &Target,
        action: &Value,
        uploads: Vec<files::File>,
    ) -> Result<BrowserResult, oc_tools::ToolError> {
        let request = uuid::Uuid::new_v4().to_string();
        let (tx, mut rx) = oneshot::channel();
        let command = encode_command(action, target.tab.as_ref(), &uploads);
        target.instance.requests.lock().insert(request.clone(), tx);
        // `Effect.onInterrupt` (cancel) and `Effect.ensuring` (forget the request).
        let mut guard = RequestGuard {
            browsers: self.clone(),
            target,
            request: request.clone(),
            settled: false,
        };
        let ids = |request: &str| {
            (
                target.session.clone(),
                target.connection.clone(),
                request.to_string(),
            )
        };
        let (session, connection, id) = ids(&request);
        self.dispatch(
            &target.instance,
            Event::RequestStarted {
                session,
                connection,
                request: id,
                command,
            },
        );
        let timeout = *self.timeout.lock();
        let result = match tokio::time::timeout(timeout, &mut rx).await {
            Ok(result) => result,
            Err(_) => {
                let (session, connection, id) = ids(&request);
                self.dispatch(
                    &target.instance,
                    Event::RequestTimedOut {
                        session,
                        connection,
                        request: id,
                    },
                );
                rx.await
            }
        };
        guard.settled = true;
        drop(guard);
        match result {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(message)) => Err(oc_tools::ToolError::new(message)),
            Err(_) => Err(oc_tools::ToolError::new(
                machine::disconnected_after_dispatch(),
            )),
        }
    }
}
