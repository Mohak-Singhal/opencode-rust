//! Attach handling: starting an attachment and its permission grant.

use super::*;

pub(super) fn attach(
    entry: Option<SessionState>,
    session: &str,
    attempt: u64,
    connection: &str,
    next: u64,
) -> Option<Step> {
    if attempt != next {
        return None;
    }
    let attaching = |sync| SessionState::Attaching {
        attempt,
        connection_id: connection.to_string(),
        sync,
    };
    match entry {
        // A sync already in flight finishes first; the grant waits for it, so two writes never interleave.
        Some(SessionState::Attaching {
            attempt: previous,
            sync,
            ..
        }) => Some(Step {
            entry: Some(attaching(sync)),
            next_attempt: next + 1,
            effects: vec![Effect::CloseAttachment {
                attempt: previous,
                outcome: Outcome::Replaced,
            }],
        }),
        Some(SessionState::Revoking { sync, .. }) => Some(Step {
            entry: Some(attaching(sync)),
            next_attempt: next + 1,
            effects: vec![],
        }),
        other => {
            let sync = PermissionSync {
                attempt: next + 1,
                allow: true,
            };
            let mut effects = Vec::new();
            if let Some(SessionState::Attached {
                attempt: previous,
                pending,
                ..
            }) = &other
            {
                effects.extend(fail_pending(pending));
                effects.push(Effect::CloseAttachment {
                    attempt: *previous,
                    outcome: Outcome::Replaced,
                });
            }
            effects.push(Effect::SyncPermissions {
                session: session.to_string(),
                attempt: sync.attempt,
                allow: true,
            });
            Some(Step {
                entry: Some(attaching(sync)),
                next_attempt: next + 2,
                effects,
            })
        }
    }
}

pub(super) fn transition_attaching(
    attempt: u64,
    connection_id: String,
    sync: PermissionSync,
    event: &Event,
    next: u64,
) -> Option<Step> {
    match event {
        Event::Permissions {
            session,
            attempt: synced,
            result,
        } => {
            if *synced != sync.attempt {
                return None;
            }
            let mut effects = sync_warning(result, sync);
            // The revoke that ran before this attachment settled; now grant.
            if !sync.allow {
                let sync = PermissionSync {
                    attempt: next,
                    allow: true,
                };
                effects.push(Effect::SyncPermissions {
                    session: session.clone(),
                    attempt: sync.attempt,
                    allow: true,
                });
                return Some(Step {
                    entry: Some(SessionState::Attaching {
                        attempt,
                        connection_id,
                        sync,
                    }),
                    next_attempt: next + 1,
                    effects,
                });
            }
            if *result == SyncResult::Synced {
                let control = json!({ "type": "attached", "connectionID": connection_id, "version": super::super::VERSION });
                return Some(Step {
                    entry: Some(SessionState::Attached {
                        attempt,
                        connection_id,
                        browser_state: json!({ "tabs": [], "focusedTabID": null }),
                        pending: Vec::new(),
                    }),
                    next_attempt: next,
                    effects: vec![Effect::EmitControl(control)],
                });
            }
            // A grant that timed out may still have written its rules; revoke them.
            let revoke = PermissionSync {
                attempt: next,
                allow: false,
            };
            effects.push(Effect::CloseAttachment {
                attempt,
                outcome: Outcome::Unavailable,
            });
            effects.push(Effect::SyncPermissions {
                session: session.clone(),
                attempt: revoke.attempt,
                allow: false,
            });
            Some(Step {
                entry: Some(SessionState::Revoking {
                    sync: revoke,
                    deleted: false,
                }),
                next_attempt: next + 1,
                effects,
            })
        }
        Event::AttachClosed {
            attempt: closed, ..
        } if *closed == attempt => closing(attempt, sync, false, next),
        Event::SessionMoved { .. } => closing(attempt, sync, false, next),
        Event::SessionDeleted { .. } => closing(attempt, sync, true, next),
        _ => None,
    }
}

pub(super) fn closing(
    attempt: u64,
    sync: PermissionSync,
    deleted: bool,
    next: u64,
) -> Option<Step> {
    Some(Step {
        entry: Some(SessionState::Revoking { sync, deleted }),
        next_attempt: next,
        effects: vec![Effect::CloseAttachment {
            attempt,
            outcome: Outcome::Closed,
        }],
    })
}
