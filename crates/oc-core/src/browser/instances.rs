//! Browsers registry: instance lookup, session watching, connection state steps and permission sync.

use super::codec::control_for_features;
use super::handle::{Handle, Instance};
use super::machine::{ConnectionState, Effect as MachineEffect, Event, SyncResult};
use super::{Browsers, CONTROL, machine};
use oc_schema::types::LocationRef;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

impl Browsers {
    /// `session.deleted` / `session.moved` end the session's attachment.
    pub(super) fn watch_sessions(self: &Arc<Self>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut rx = self.bus.subscribe();
        let me = Arc::downgrade(self);
        handle.spawn(async move {
            loop {
                let event = match rx.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };
                if event.kind != "session.deleted" && event.kind != "session.moved" {
                    continue;
                }
                let Some(me) = me.upgrade() else { return };
                let Some(session) = event.data.get("sessionID").and_then(Value::as_str) else {
                    continue;
                };
                let instances: Vec<Arc<Instance>> = me.instances.lock().values().cloned().collect();
                for instance in instances {
                    let session = session.to_string();
                    let event = if event.kind == "session.deleted" {
                        Event::SessionDeleted { session }
                    } else {
                        Event::SessionMoved { session }
                    };
                    me.dispatch(&instance, event);
                }
            }
        });
    }

    pub(super) fn instance(self: &Arc<Self>, key: &str, location: &LocationRef) -> Arc<Instance> {
        self.watching.call_once(|| self.watch_sessions());
        self.instances
            .lock()
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(Instance {
                    key: key.to_string(),
                    location: location.clone(),
                    closed: CancellationToken::new(),
                    machine: Mutex::new(ConnectionState::default()),
                    attachments: Mutex::new(HashMap::new()),
                    requests: Mutex::new(HashMap::new()),
                    stream_tunnel_enabled: AtomicBool::new(false),
                })
            })
            .clone()
    }

    /// The location's RPC service closed (eviction, shutdown): pending calls fail with `rpc.unavailable`, the
    /// plugin is disposed (its attachments close and revoke their rules) and a later call starts a fresh instance.
    pub fn close_location(self: &Arc<Self>, key: &str) {
        let Some(instance) = self.instances.lock().remove(key) else {
            return;
        };
        instance.closed.cancel();
        self.dispatch(&instance, Event::Disposed);
    }

    /// The plugin restarted or was disabled at the location (its scope closed): every attachment ends with
    /// `closed` and revokes its rules, and the next call reaches a fresh instance.
    pub fn restart(self: &Arc<Self>, key: &str) {
        let Some(instance) = self.instances.lock().remove(key) else {
            return;
        };
        self.dispatch(&instance, Event::Disposed);
    }

    /// Whether a session at the location has a desktop attached.
    pub fn attached(&self, key: &str, session_id: &str) -> bool {
        self.instances.lock().get(key).is_some_and(|i| {
            matches!(
                i.machine.lock().sessions.get(session_id),
                Some(machine::SessionState::Attached { .. })
            )
        })
    }

    /// Feeds one event to the instance's machine and performs its effects.
    pub(super) fn dispatch(self: &Arc<Self>, instance: &Arc<Instance>, event: Event) {
        let mut state = instance.machine.lock();
        self.step(instance, &mut state, event);
    }

    pub(super) fn step(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        state: &mut ConnectionState,
        event: Event,
    ) {
        // Whether a tool call waiting on a request was woken: it resumes before the forked sync runs.
        let mut woken = false;
        for effect in machine::transition(state, event) {
            match effect {
                MachineEffect::SyncPermissions {
                    session,
                    attempt,
                    allow,
                } => self.sync_permissions(instance, session, attempt, allow, woken),
                MachineEffect::CloseAttachment { attempt, outcome } => {
                    let handle = instance.attachments.lock().remove(&attempt);
                    if let Some(handle) = handle {
                        handle.finish(outcome);
                    }
                }
                MachineEffect::EmitControl(mut control) => {
                    control = control_for_features(
                        control,
                        instance.stream_tunnel_enabled.load(Ordering::SeqCst),
                    );
                    self.bus
                        .publish(CONTROL, control, Some(instance.location.clone()));
                }
                MachineEffect::SettleRequest {
                    request,
                    settlement,
                } => {
                    let sender = instance.requests.lock().remove(&request);
                    if let Some(sender) = sender {
                        woken |= sender.send(settlement).is_ok();
                    }
                }
                MachineEffect::Warn { message, error } => {
                    tracing::warn!(error = error.unwrap_or_default(), "{message}")
                }
                MachineEffect::NotifyDrained => {}
            }
        }
    }

    /// `syncPermissions`: reads the session and, when its browser rules differ, replaces them; the outcome goes back
    /// to the machine. Runs in the background, like upstream's fork into the plugin's `work` scope.
    ///
    /// A forked fiber runs once the running ones yield. When the same transition woke a tool call that waited on a
    /// request (`woken`), that call's fiber goes first and carries the session's drain on without yielding until it
    /// waits for the provider again: the sync then runs only once the session's next step sent its request (its
    /// context already read), or once its execution ended.
    pub(super) fn sync_permissions(
        self: &Arc<Self>,
        instance: &Arc<Instance>,
        session: String,
        attempt: u64,
        allow: bool,
        woken: bool,
    ) {
        let gate = woken.then(|| crate::yields::Yield::register(&self.bus, &session));
        let (me, instance) = (self.clone(), instance.clone());
        let sync = {
            let (sessions, session) = (self.sessions.clone(), session.clone());
            move || -> Result<(), String> {
                let current = sessions.get(&session).map_err(|e| e.to_string())?;
                match machine::reconcile(current.permissions.as_deref().unwrap_or(&[]), allow) {
                    Some(permissions) => sessions
                        .set_permissions(&session, permissions)
                        .map_err(|e| e.to_string()),
                    None => Ok(()),
                }
            }
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            std::thread::spawn(move || {
                let result = match sync() {
                    Ok(()) => SyncResult::Synced,
                    Err(error) => SyncResult::Failed(error),
                };
                me.dispatch(
                    &instance,
                    Event::Permissions {
                        session,
                        attempt,
                        result,
                    },
                );
            });
            return;
        };
        runtime.spawn(async move {
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let result = match tokio::time::timeout(
                machine::PERMISSION_SYNC_TIMEOUT,
                tokio::task::spawn_blocking(sync),
            )
            .await
            {
                Ok(Ok(Ok(()))) => SyncResult::Synced,
                Ok(Ok(Err(error))) => SyncResult::Failed(error),
                Ok(Err(error)) => SyncResult::Failed(error.to_string()),
                Err(_) => SyncResult::TimedOut,
            };
            me.dispatch(
                &instance,
                Event::Permissions {
                    session,
                    attempt,
                    result,
                },
            );
        });
    }
}
