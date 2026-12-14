//! Terminal list, selection, creation and attachment over the PTY WebSocket.

use super::TermState;
use super::protocol::handle_message;
use crate::app::{App, Toast};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message as WsMessage;

impl App {
    /// Terminals of a session and the selected one.
    pub fn session_terminals(&self, sid: &str) -> (Vec<Value>, Option<String>) {
        let list = self.terminal_lists.get(sid).cloned().unwrap_or_default();
        let selected = self
            .keyed
            .get("session-terminal-selection")
            .and_then(|v| {
                v.pointer(&format!("/sessions/{sid}"))
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string())
            })
            .filter(|id| {
                list.iter()
                    .any(|t| t.get("id").and_then(|x| x.as_str()) == Some(id.as_str()))
            });
        (list, selected)
    }

    pub fn refresh_terminals(&mut self, sid: &str) {
        let c = self.client.clone();
        let s = sid.to_string();
        self.spawn(
            async move { c.terminals(&s).await.map(|l| (s, l)) },
            |app, r| {
                if let Ok((sid, list)) = r {
                    app.terminal_lists.insert(sid, list);
                    app.dirty = true;
                }
            },
        );
    }

    pub fn select_terminal(&mut self, sid: &str, pty: Option<&str>) {
        let sid = sid.to_string();
        let pty = pty.map(|p| p.to_string());
        let p2 = pty.clone();
        self.keyed.update("session-terminal-selection", move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            if !v.get("sessions").is_some_and(|s| s.is_object()) {
                v["sessions"] = serde_json::json!({});
            }
            v["sessions"][sid] = match p2 {
                Some(p) => Value::String(p),
                None => Value::Null,
            };
        });
        if let Some(p) = pty {
            // A selected terminal takes the right pane from a panel.
            if self.active_panel().is_some() {
                self.close_panel();
            }
            self.attach_terminal(&p);
            self.right_focus = true;
        } else {
            self.right_focus = false;
        }
        self.dirty = true;
    }

    pub fn new_terminal(&mut self, sid: &str) {
        let c = self.client.clone();
        let s = sid.to_string();
        let cwd = self
            .store
            .session(sid)
            .map(|x| x.location.directory.clone());
        self.spawn(
            async move {
                let t = c.terminal_create(&s, cwd.as_deref()).await?;
                let list = c.terminals(&s).await?;
                Ok((s, t, list))
            },
            |app, r| match r {
                Ok((sid, t, list)) => {
                    app.terminal_lists.insert(sid.clone(), list);
                    if let Some(id) = t.get("id").and_then(|x| x.as_str()) {
                        let id = id.to_string();
                        app.select_terminal(&sid, Some(&id));
                    }
                }
                Err(_) => app.toast(Toast::new("error", "Unable to load terminal")),
            },
        );
    }

    /// Start (once) the WebSocket attachment for a PTY.
    pub fn attach_terminal(&mut self, pty: &str) {
        if self.terminal_states.contains_key(pty) {
            return;
        }
        self.terminal_states
            .insert(pty.to_string(), TermState::new(pty));
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let c = self.client.clone();
        let tx = self.tx.clone();
        let id = pty.to_string();
        let attachment = crate::util::id_body(false);
        let (in_tx, mut in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        if let Some(st) = self.terminal_states.get_mut(pty) {
            st.tx = Some(in_tx);
        }
        let apply = move |id: String, f: Box<dyn FnOnce(&mut TermState) + Send>| {
            let _ = tx.send(crate::app::AppMsg::Apply(Box::new(move |app: &mut App| {
                if let Some(st) = app.terminal_states.get_mut(&id) {
                    f(st);
                }
                app.dirty = true;
            })));
        };
        handle.spawn(async move {
            let fail = |m: &str| {
                let m = m.to_string();
                apply(id.clone(), Box::new(move |st| st.failure = Some(m)));
            };
            let snapshot = match c.terminal_snapshot(&id).await {
                Ok(s) => s,
                Err(_) => return fail("Terminal connection failed"),
            };
            let cols = snapshot
                .pointer("/info/size/cols")
                .and_then(|v| v.as_u64())
                .unwrap_or(80) as u16;
            let rows = snapshot
                .pointer("/info/size/rows")
                .and_then(|v| v.as_u64())
                .unwrap_or(24) as u16;
            let tail = snapshot
                .pointer("/info/output/tail")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            use base64::Engine;
            let checkpoint = snapshot
                .get("checkpoint")
                .and_then(|v| v.as_str())
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .unwrap_or_default();
            apply(
                id.clone(),
                Box::new(move |st| {
                    st.set_size(rows, cols);
                    st.process(&checkpoint);
                }),
            );
            let ticket = match c.terminal_ticket(&id).await {
                Ok(t) => t,
                Err(_) => return fail("Terminal connection failed"),
            };
            let url = c.terminal_url(&id, &ticket, tail, &attachment);
            let Ok((ws, _)) = tokio_tungstenite::connect_async(url).await else {
                return fail("Terminal connection failed");
            };
            let (mut sink, mut stream) = ws.split();
            loop {
                tokio::select! {
                    out = in_rx.recv() => match out {
                        Some(frame) => {
                            if sink.send(WsMessage::Binary(frame.into())).await.is_err() {
                                return fail("Terminal connection failed");
                            }
                        }
                        None => return,
                    },
                    msg = stream.next() => match msg {
                        Some(Ok(WsMessage::Binary(data))) => {
                            let data = data.to_vec();
                            apply(id.clone(), Box::new(move |st| st.process(&data)));
                        }
                        Some(Ok(WsMessage::Text(text))) => {
                            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                            let att = attachment.clone();
                            apply(id.clone(), Box::new(move |st| handle_message(st, &v, &att)));
                        }
                        Some(Ok(WsMessage::Close(_))) | None => {
                            apply(id.clone(), Box::new(|st| {
                                if !st.exited {
                                    st.failure = Some("Terminal disconnected".into());
                                }
                                st.attached = false;
                            }));
                            return;
                        }
                        Some(Err(_)) => return fail("Terminal connection failed"),
                        _ => {}
                    }
                }
            }
        });
    }
}
