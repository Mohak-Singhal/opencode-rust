//! Permission revokes, plugin disposal and sync warnings.

use super::*;

pub(super) fn transition_revoking(
    sync: PermissionSync,
    deleted: bool,
    event: &Event,
    next: u64,
) -> Option<Step> {
    match event {
        Event::SessionDeleted { .. } => {
            if deleted {
                return None;
            }
            Some(Step {
                entry: Some(SessionState::Revoking {
                    sync,
                    deleted: true,
                }),
                next_attempt: next,
                effects: vec![],
            })
        }
        Event::Permissions {
            session,
            attempt,
            result,
        } => {
            if *attempt != sync.attempt {
                return None;
            }
            let mut effects = sync_warning(result, sync);
            // A grant settled after its attachment closed, or timed out and may still have written: revoke it.
            if sync.allow && !deleted {
                let revoke = PermissionSync {
                    attempt: next,
                    allow: false,
                };
                effects.push(Effect::SyncPermissions {
                    session: session.clone(),
                    attempt: revoke.attempt,
                    allow: false,
                });
                return Some(Step {
                    entry: Some(SessionState::Revoking {
                        sync: revoke,
                        deleted: false,
                    }),
                    next_attempt: next + 1,
                    effects,
                });
            }
            Some(Step {
                entry: None,
                next_attempt: next,
                effects,
            })
        }
        _ => None,
    }
}

pub(super) fn dispose(state: &mut ConnectionState) -> Vec<Effect> {
    if state.disposed {
        return vec![];
    }
    let mut effects = Vec::new();
    let mut sessions = IndexMap::new();
    let mut next = state.next_attempt;
    for (session, entry) in std::mem::take(&mut state.sessions) {
        match entry {
            SessionState::Revoking { .. } => {
                sessions.insert(session, entry);
            }
            SessionState::Attaching { attempt, sync, .. } => {
                sessions.insert(
                    session,
                    SessionState::Revoking {
                        sync,
                        deleted: false,
                    },
                );
                effects.push(Effect::CloseAttachment {
                    attempt,
                    outcome: Outcome::Closed,
                });
            }
            SessionState::Attached {
                attempt, pending, ..
            } => {
                let step = revoke_attached(attempt, &pending, &session, next);
                if let Some(entry) = step.entry {
                    sessions.insert(session, entry);
                }
                effects.extend(step.effects);
                next = step.next_attempt;
            }
        }
    }
    if sessions.is_empty() {
        effects.push(Effect::NotifyDrained);
    }
    *state = ConnectionState {
        disposed: true,
        next_attempt: next,
        sessions,
    };
    effects
}

pub(super) fn sync_warning(result: &SyncResult, sync: PermissionSync) -> Vec<Effect> {
    let action = if sync.allow { "grant" } else { "revoke" };
    match result {
        SyncResult::Synced => vec![],
        SyncResult::Failed(error) => {
            vec![Effect::Warn {
                message: format!("Browser permission {action} failed"),
                error: Some(error.clone()),
            }]
        }
        SyncResult::TimedOut => vec![Effect::Warn {
            message: format!(
                "Browser permission {action} timed out after {} ms",
                PERMISSION_SYNC_TIMEOUT.as_millis()
            ),
            error: None,
        }],
    }
}
