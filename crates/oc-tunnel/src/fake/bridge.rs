//! The bridge WebSocket.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{Bridge, Inner, ToBridge, ToPublic};

fn describe(message: &Message) -> Value {
    match message {
        Message::Text(t) => {
            serde_json::from_str::<Value>(t.as_str()).unwrap_or_else(|_| json!({"raw": t.as_str()}))
        }
        Message::Binary(b) => {
            let conn = if b.len() >= 4 {
                Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            } else {
                None
            };
            json!({"binary": b.len(), "conn": conn})
        }
        Message::Close(c) => {
            json!({"close": c.as_ref().map(|c| json!({"code": c.code, "reason": c.reason.as_str()}))})
        }
        Message::Ping(_) => json!({"ws_ping": true}),
        Message::Pong(_) => json!({"ws_pong": true}),
    }
}

pub(super) async fn bridge(inner: Arc<Inner>, id: String, mut socket: WebSocket) {
    let (tx, mut rx) = mpsc::unbounded_channel::<ToBridge>();
    let conns: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<ToPublic>>>> = Arc::default();
    let mut registered: Option<Arc<Bridge>> = None;
    loop {
        tokio::select! {
            command = rx.recv() => {
                let Some(command) = command else { break };
                let message = match command {
                    ToBridge::Text(t) => Message::Text(t.into()),
                    ToBridge::Binary(b) => Message::Binary(b.into()),
                    ToBridge::Close(code, reason) => {
                        inner.record(json!({"to_client": {"close": {"code": code, "reason": reason}}}));
                        let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                        break;
                    }
                    ToBridge::Drop => {
                        inner.record(json!({"to_client": "drop"}));
                        break;
                    }
                };
                if !matches!(message, Message::Binary(_)) {
                    inner.record(json!({"to_client": describe(&message)}));
                }
                if socket.send(message).await.is_err() {
                    break;
                }
            }
            message = socket.recv() => {
                let Some(Ok(message)) = message else {
                    inner.record(json!({"from_client": "eof"}));
                    break;
                };
                let entry = describe(&message);
                let value: Value = match &message {
                    Message::Text(t) => serde_json::from_str(t.as_str()).unwrap_or(Value::Null),
                    _ => Value::Null,
                };
                if !matches!(message, Message::Binary(_)) {
                    inner.record(json!({"from_client": entry}));
                }
                match message {
                    Message::Close(_) => break,
                    Message::Binary(b) if b.len() >= 4 => {
                        let conn = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                        if let Some(public) = conns.lock().get(&conn) {
                            let _ = public.send(ToPublic::Data(b[4..].to_vec()));
                        }
                    }
                    Message::Text(_) => match value.get("type").and_then(Value::as_str) {
                        Some("attach") if registered.is_none() => {
                            let options = inner.options.lock().clone();
                            let tunnel = inner.tunnels.lock().get(&id).cloned();
                            let token = value.get("token").and_then(Value::as_str);
                            let reply = match (&tunnel, &options.attach_error) {
                                (_, Some(code)) => json!({"type": "attach_error", "code": code}),
                                (None, _) => json!({"type": "attach_error", "code": "tunnel_not_bound"}),
                                (Some(t), _) if Some(t.token.as_str()) != token => json!({"type": "attach_error", "code": "bad_token"}),
                                (Some(t), _) if t.state.get("type").and_then(Value::as_str) != Some("ready") => {
                                    json!({"type": "attach_error", "code": "cert_not_ready"})
                                }
                                (Some(_), _) => json!({
                                    "type": "attached",
                                    "session": inner.id("ses"),
                                    "routes": value.get("routes").cloned().unwrap_or(json!([])),
                                    "heartbeat_ms": options.heartbeat_ms,
                                    "idle_timeout_ms": options.idle_timeout_ms,
                                }),
                            };
                            inner.record(json!({"to_client": reply}));
                            if socket.send(Message::Text(reply.to_string().into())).await.is_err() {
                                break;
                            }
                            if reply["type"] == "attached" {
                                let tunnel = tunnel.expect("tunnel");
                                let entry = Arc::new(Bridge { tunnel: tunnel.id.clone(), hostname: tunnel.hostname.clone(), tx: tx.clone(), conns: conns.clone() });
                                inner.bridges.lock().push(entry.clone());
                                registered = Some(entry);
                            }
                        }
                        Some("ping") => {
                            let reply = json!({"type": "pong", "time_sent": value["time_sent"]});
                            inner.record(json!({"to_client": reply}));
                            let _ = socket.send(Message::Text(reply.to_string().into())).await;
                        }
                        Some("end") => {
                            let conn = value["conn"].as_u64().unwrap_or(0) as u32;
                            if let Some(public) = conns.lock().get(&conn) {
                                let _ = public.send(ToPublic::End);
                            }
                        }
                        Some("reset") => {
                            let conn = value["conn"].as_u64().unwrap_or(0) as u32;
                            if let Some(public) = conns.lock().remove(&conn) {
                                let _ = public.send(ToPublic::Reset);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    if let Some(entry) = registered {
        inner.bridges.lock().retain(|b| !Arc::ptr_eq(b, &entry));
    }
    for (_, public) in conns.lock().drain() {
        let _ = public.send(ToPublic::Reset);
    }
}
