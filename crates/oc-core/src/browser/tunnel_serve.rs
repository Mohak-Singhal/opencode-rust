//! Tunnel tickets, grants and serving of tunnel streams for browser sessions.

use super::failure::RpcFailure;
use super::handle::Instance;
use super::machine::Event;
use super::{Browsers, gateway, machine, stream_mux};
use base64::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

impl Browsers {
    pub(super) fn tunnel_ticket(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        input: &Value,
        tunnel_enabled: bool,
        session: String,
        connection: String,
    ) -> Result<Value, RpcFailure> {
        if !tunnel_enabled {
            return Err(RpcFailure::unavailable(
                "Browser stream tunnel is disabled.",
            ));
        }
        let attempt =
            machine::select_attachment(&instance.machine.lock(), &session, &connection)
                .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable."))?;
        let protocol = input["protocol"].as_u64().unwrap_or_default() as u16;
        let binding = gateway::Binding {
            location: instance.location.clone(),
            session_id: session,
            connection_id: connection,
            generation: attempt,
            protocol,
        };
        let issued = self
            .tunnel_gateway
            .issue_if_enabled(tunnel_enabled, binding, gateway::Gateway::now_ms())
            .map_err(|error| {
                RpcFailure::unavailable(match error {
                    gateway::IssueError::Capacity => {
                        String::from("Too many pending browser tunnel upgrade tickets.")
                    }
                    gateway::IssueError::Disabled => {
                        String::from("Browser stream tunnel is disabled.")
                    }
                    gateway::IssueError::Random => {
                        String::from("Could not create browser tunnel ticket.")
                    }
                })
            })?;
        Ok(serde_json::to_value(issued).unwrap_or(Value::Null))
    }

    pub(super) async fn tunnel_grant(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        input: &Value,
        tunnel_enabled: bool,
        session: &str,
        connection: &str,
    ) -> Result<Value, RpcFailure> {
        if !tunnel_enabled {
            return Err(RpcFailure::unavailable(
                "Browser stream tunnel is disabled.",
            ));
        }
        let attempt =
            machine::select_attachment(&instance.machine.lock(), &session, &connection)
                .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable."))?;
        let handle = instance
            .attachments
            .lock()
            .get(&attempt)
            .cloned()
            .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable."))?;
        let host = input["target"]["host"].as_str().unwrap_or_default();
        let port = input["target"]["port"].as_u64().unwrap_or_default() as u16;
        let extra: Vec<u16> = input["ports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|port| port.as_u64().and_then(|n| u16::try_from(n).ok()))
            .collect();
        handle
            .stream_policy
            .lock()
            .await
            .grant(host, port, &extra)
            .map_err(|error| RpcFailure::unavailable(error.message))?;
        Ok(Value::Null)
    }

    pub(super) async fn tunnel_io(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        method: &str,
        input: &Value,
        session: &str,
        connection: &str,
    ) -> Result<Value, RpcFailure> {
        let handle = machine::select_attachment(&instance.machine.lock(), &session, &connection)
            .and_then(|attempt| instance.attachments.lock().get(&attempt).cloned())
            .ok_or_else(|| {
                RpcFailure::unavailable(
                    "Browser attachment is unavailable; its network connections were closed.",
                )
            })?;
        let tunnel = input["tunnelID"].as_str().unwrap_or_default();
        let outcome =
            match method {
                "tunnel.open" => {
                    let host = input["target"]["host"].as_str().unwrap_or_default();
                    let port = input["target"]["port"].as_u64().unwrap_or(0) as u16;
                    handle.tunnels.open(host, port).await.map(Value::String)
                }
                "tunnel.read" => handle.tunnels.read(tunnel).await.map(
                    |chunk| json!({ "data": base64::engine::general_purpose::STANDARD.encode(&chunk.data), "eof": chunk.eof }),
                ),
                "tunnel.write" => {
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(input["data"].as_str().unwrap_or_default())
                        .unwrap_or_default();
                    let end = input["end"].as_bool().unwrap_or(false);
                    handle.tunnels.write(tunnel, &data, end).await.map(|_| Value::Null)
                }
                _ => {
                    handle.tunnels.close(tunnel);
                    Ok(Value::Null)
                }
            };
        outcome.map_err(RpcFailure::unavailable)
    }

    /// `attach`: registers the desktop's attempt and waits for its end. The machine grants the browser to the
    /// session and announces `attached` once that write settled.
    pub fn consume_tunnel_ticket(&self, input: &gateway::Upgrade) -> Option<gateway::Binding> {
        self.tunnel_gateway
            .consume(input, gateway::Gateway::now_ms())
    }

    /// Runs a consumed ticket against its still-live attachment. Replacing the WebSocket cancels the previous mux;
    /// closing the current stream ends the attachment and revokes its permissions/tunnels.
    pub async fn serve_tunnel(
        self: &Arc<Self>,
        binding: gateway::Binding,
        socket: Box<dyn stream_mux::BinarySocket>,
    ) -> Result<stream_mux::CloseInfo, String> {
        let key = crate::location::canonical_directory(&binding.location.directory);
        let instance = self
            .instances
            .lock()
            .get(&key)
            .cloned()
            .ok_or_else(|| "Browser attachment is unavailable.".to_string())?;
        if instance.location != binding.location {
            return Err("Browser attachment location does not match the ticket.".into());
        }
        let attempt = machine::select_attachment(
            &instance.machine.lock(),
            &binding.session_id,
            &binding.connection_id,
        )
        .filter(|attempt| *attempt == binding.generation)
        .ok_or_else(|| "Browser attachment is unavailable.".to_string())?;
        let handle = instance
            .attachments
            .lock()
            .get(&attempt)
            .cloned()
            .ok_or_else(|| "Browser attachment is unavailable.".to_string())?;
        let generation = handle
            .stream_generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        if let Some(previous) = handle
            .stream_cancel
            .lock()
            .replace(CancellationToken::new())
        {
            previous.cancel();
        }
        let cancel = handle
            .stream_cancel
            .lock()
            .as_ref()
            .cloned()
            .expect("stream cancellation token installed");
        let result = stream_mux::serve(socket, handle.stream_policy.clone(), cancel).await;
        if handle.stream_generation.load(Ordering::SeqCst) == generation {
            handle.stream_cancel.lock().take();
            self.dispatch(
                &instance,
                Event::AttachClosed {
                    session: binding.session_id,
                    attempt,
                },
            );
        }
        Ok(result)
    }
}
