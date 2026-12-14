//! Attached sessions: browser state, pending commands and their settlement.

use super::*;

pub(super) fn transition_attached(
    attempt: u64,
    connection_id: String,
    browser_state: Value,
    mut pending: Vec<(String, Value)>,
    event: &Event,
    next: u64,
) -> Option<Step> {
    let session_of = |s: &str| s.to_string();
    match event {
        Event::StateUpdated {
            connection, state, ..
        } => {
            if *connection != connection_id || *state == browser_state {
                return None;
            }
            Some(Step {
                entry: Some(SessionState::Attached {
                    attempt,
                    connection_id,
                    browser_state: state.clone(),
                    pending,
                }),
                next_attempt: next,
                effects: vec![],
            })
        }
        Event::RequestStarted {
            request, command, ..
        } => {
            if pending.iter().any(|(id, _)| id == request) {
                return None;
            }
            pending.push((request.clone(), command.clone()));
            let control =
                json!({ "type": "command", "connectionID": connection_id, "requestID": request });
            Some(Step {
                entry: Some(SessionState::Attached {
                    attempt,
                    connection_id,
                    browser_state,
                    pending,
                }),
                next_attempt: next,
                effects: vec![Effect::EmitControl(control)],
            })
        }
        Event::RequestSettled {
            connection,
            request,
            ..
        }
        | Event::RequestTimedOut {
            connection,
            request,
            ..
        }
        | Event::RequestCancelled {
            connection,
            request,
            ..
        } => {
            if *connection != connection_id {
                return None;
            }
            let index = pending.iter().position(|(id, _)| id == request)?;
            let (_, command) = pending.remove(index);
            let effects = settle_request(&connection_id, event, &command);
            Some(Step {
                entry: Some(SessionState::Attached {
                    attempt,
                    connection_id,
                    browser_state,
                    pending,
                }),
                next_attempt: next,
                effects,
            })
        }
        Event::SessionDeleted { .. } => {
            let mut effects = fail_pending(&pending);
            effects.push(Effect::CloseAttachment {
                attempt,
                outcome: Outcome::Closed,
            });
            Some(Step {
                entry: None,
                next_attempt: next,
                effects,
            })
        }
        Event::AttachClosed {
            session,
            attempt: closed,
        } if *closed == attempt => Some(revoke_attached(
            attempt,
            &pending,
            &session_of(session),
            next,
        )),
        Event::SessionMoved { session } => Some(revoke_attached(attempt, &pending, session, next)),
        _ => None,
    }
}

pub(super) fn revoke_attached(
    attempt: u64,
    pending: &[(String, Value)],
    session: &str,
    next: u64,
) -> Step {
    let sync = PermissionSync {
        attempt: next,
        allow: false,
    };
    let mut effects = fail_pending(pending);
    effects.push(Effect::CloseAttachment {
        attempt,
        outcome: Outcome::Closed,
    });
    effects.push(Effect::SyncPermissions {
        session: session.to_string(),
        attempt: sync.attempt,
        allow: false,
    });
    Step {
        entry: Some(SessionState::Revoking {
            sync,
            deleted: false,
        }),
        next_attempt: next + 1,
        effects,
    }
}

pub(super) fn settle_request(connection: &str, event: &Event, command: &Value) -> Vec<Effect> {
    let (request, settlement) = match event {
        Event::RequestSettled {
            request, outcome, ..
        } => (request, Some(outcome.clone())),
        Event::RequestTimedOut { request, .. } | Event::RequestCancelled { request, .. } => {
            (request, None)
        }
        _ => return vec![],
    };
    let cancel = Effect::EmitControl(
        json!({ "type": "cancel", "connectionID": connection, "requestID": request }),
    );
    match event {
        // The interrupted caller no longer waits; only the desktop needs to stop.
        Event::RequestCancelled { .. } => vec![cancel],
        Event::RequestTimedOut { .. } => {
            let action = command["action"]["type"].as_str().unwrap_or_default();
            vec![
                Effect::SettleRequest {
                    request: request.clone(),
                    settlement: Err(timed_out(action)),
                },
                cancel,
            ]
        }
        _ => vec![Effect::SettleRequest {
            request: request.clone(),
            settlement: settlement.unwrap_or_else(|| Err(String::new())),
        }],
    }
}

pub(super) fn fail_pending(pending: &[(String, Value)]) -> Vec<Effect> {
    pending
        .iter()
        .map(|(request, _)| Effect::SettleRequest {
            request: request.clone(),
            settlement: Err(disconnected_after_dispatch()),
        })
        .collect()
}
