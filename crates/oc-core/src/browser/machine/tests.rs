//! Unit tests for `browser::machine`.

use super::*;
use oc_schema::types::{Effect as Rule, PermissionRule};

fn attach(state: &mut ConnectionState, session: &str, connection: &str) -> (u64, Vec<Effect>) {
    let attempt = state.next_attempt;
    let effects = transition(
        state,
        Event::AttachStarted {
            session: session.into(),
            attempt,
            connection: connection.into(),
        },
    );
    (attempt, effects)
}

fn synced(state: &mut ConnectionState, session: &str, attempt: u64) -> Vec<Effect> {
    transition(
        state,
        Event::Permissions {
            session: session.into(),
            attempt,
            result: SyncResult::Synced,
        },
    )
}

fn sync_attempt(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|e| match e {
            Effect::SyncPermissions { attempt, .. } => Some(*attempt),
            _ => None,
        })
        .expect("a permission sync")
}

#[test]
fn grant_then_attached_then_revoke_on_close() {
    let mut state = ConnectionState::default();
    let (attempt, effects) = attach(&mut state, "ses_1", "c1");
    assert_eq!(
        effects,
        vec![Effect::SyncPermissions {
            session: "ses_1".into(),
            attempt: 2,
            allow: true
        }]
    );
    assert_eq!(
        synced(&mut state, "ses_1", 2),
        vec![Effect::EmitControl(
            json!({"type": "attached", "connectionID": "c1", "version": 4})
        )]
    );
    let effects = transition(
        &mut state,
        Event::AttachClosed {
            session: "ses_1".into(),
            attempt,
        },
    );
    assert_eq!(
        effects,
        vec![
            Effect::CloseAttachment {
                attempt,
                outcome: Outcome::Closed
            },
            Effect::SyncPermissions {
                session: "ses_1".into(),
                attempt: 3,
                allow: false
            },
        ]
    );
    assert!(synced(&mut state, "ses_1", 3).is_empty());
    assert!(state.sessions.is_empty());
}

#[test]
fn a_replacement_grants_again_without_revoking_first() {
    let mut state = ConnectionState::default();
    let (first, effects) = attach(&mut state, "ses_1", "c1");
    synced(&mut state, "ses_1", sync_attempt(&effects));
    let (_, effects) = attach(&mut state, "ses_1", "c2");
    assert_eq!(
        effects[0],
        Effect::CloseAttachment {
            attempt: first,
            outcome: Outcome::Replaced
        }
    );
    assert!(matches!(
        effects[1],
        Effect::SyncPermissions { allow: true, .. }
    ));
    // The old attachment's own close afterwards changes nothing.
    assert!(
        transition(
            &mut state,
            Event::AttachClosed {
                session: "ses_1".into(),
                attempt: first
            }
        )
        .is_empty()
    );
}

#[test]
fn an_attach_during_a_revoke_waits_for_it() {
    let mut state = ConnectionState::default();
    let (first, effects) = attach(&mut state, "ses_1", "c1");
    synced(&mut state, "ses_1", sync_attempt(&effects));
    let revoke = sync_attempt(&transition(
        &mut state,
        Event::AttachClosed {
            session: "ses_1".into(),
            attempt: first,
        },
    ));
    let (_, effects) = attach(&mut state, "ses_1", "c2");
    assert!(effects.is_empty());
    let effects = synced(&mut state, "ses_1", revoke);
    assert!(matches!(
        effects[..],
        [Effect::SyncPermissions { allow: true, .. }]
    ));
    let effects = synced(&mut state, "ses_1", sync_attempt(&effects));
    assert!(matches!(effects[..], [Effect::EmitControl(_)]));
}

#[test]
fn a_failed_grant_ends_the_attach_and_revokes() {
    let mut state = ConnectionState::default();
    let (attempt, effects) = attach(&mut state, "ses_1", "c1");
    let effects = transition(
        &mut state,
        Event::Permissions {
            session: "ses_1".into(),
            attempt: sync_attempt(&effects),
            result: SyncResult::TimedOut,
        },
    );
    assert!(
        matches!(&effects[0], Effect::Warn { message, .. } if message == "Browser permission grant timed out after 10000 ms")
    );
    assert_eq!(
        effects[1],
        Effect::CloseAttachment {
            attempt,
            outcome: Outcome::Unavailable
        }
    );
    assert!(matches!(
        effects[2],
        Effect::SyncPermissions { allow: false, .. }
    ));
}

#[test]
fn requests_settle_time_out_and_fail_on_disposal() {
    let mut state = ConnectionState::default();
    let (_, effects) = attach(&mut state, "ses_1", "c1");
    synced(&mut state, "ses_1", sync_attempt(&effects));
    let command = json!({"action": {"type": "tabs.list"}, "files": []});
    let start = |request: &str| Event::RequestStarted {
        session: "ses_1".into(),
        connection: "c1".into(),
        request: request.into(),
        command: command.clone(),
    };
    assert_eq!(
        transition(&mut state, start("r1")),
        vec![Effect::EmitControl(
            json!({"type": "command", "connectionID": "c1", "requestID": "r1"})
        )]
    );
    assert_eq!(
        select_pending_command(&state, "ses_1", "c1", "r1"),
        Some(command.clone())
    );
    let effects = transition(
        &mut state,
        Event::RequestTimedOut {
            session: "ses_1".into(),
            connection: "c1".into(),
            request: "r1".into(),
        },
    );
    assert!(
        matches!(&effects[0], Effect::SettleRequest { settlement: Err(m), .. } if m.starts_with("[browser.timeout] browser.tabs.list did not finish within 60 seconds"))
    );
    assert_eq!(
        effects[1],
        Effect::EmitControl(json!({"type": "cancel", "connectionID": "c1", "requestID": "r1"}))
    );
    transition(&mut state, start("r2"));
    let effects = transition(&mut state, Event::Disposed);
    assert_eq!(
        effects[0],
        Effect::SettleRequest {
            request: "r2".into(),
            settlement: Err(disconnected_after_dispatch())
        }
    );
    assert!(matches!(
        effects[1],
        Effect::CloseAttachment {
            outcome: Outcome::Closed,
            ..
        }
    ));
    let revoke = sync_attempt(&effects);
    // A request started after the attachment went away was never sent.
    assert!(
        matches!(&transition(&mut state, start("r3"))[..], [Effect::SettleRequest { settlement: Err(m), .. }] if m.contains("before this action was sent"))
    );
    assert_eq!(
        synced(&mut state, "ses_1", revoke),
        vec![Effect::NotifyDrained]
    );
}

#[test]
fn targets() {
    let mut state = ConnectionState::default();
    let action = json!({"type": "snapshot", "tabID": "tab_1"});
    assert!(
        select_target(&state, "ses_1", &action)
            .unwrap_err()
            .contains("No desktop browser is connected")
    );
    let (_, effects) = attach(&mut state, "ses_1", "c1");
    assert!(
        select_target(&state, "ses_1", &action)
            .unwrap_err()
            .contains("still connecting")
    );
    synced(&mut state, "ses_1", sync_attempt(&effects));
    assert!(
        select_target(&state, "ses_1", &action)
            .unwrap_err()
            .starts_with("[browser.tab_unavailable]")
    );
    let tab = json!({"id": "tab_1", "generation": 2});
    transition(
        &mut state,
        Event::StateUpdated {
            session: "ses_1".into(),
            connection: "c1".into(),
            state: json!({"tabs": [tab], "focusedTabID": null}),
        },
    );
    assert_eq!(
        select_target(&state, "ses_1", &action),
        Ok(("c1".into(), Some(tab)))
    );
}

#[test]
fn reconcile_keeps_one_set_of_allows() {
    let rule = |action: &str, resource: &str, effect: Rule| PermissionRule {
        action: action.into(),
        resource: resource.into(),
        effect,
    };
    let allows = vec![
        rule("browser", "*", Rule::Allow),
        rule("skill", "browser", Rule::Allow),
    ];
    assert_eq!(reconcile(&allows, true), None);
    assert_eq!(reconcile(&allows, false), Some(vec![]));
    let mixed = vec![
        rule("browser", "*", Rule::Allow),
        rule("read", "*", Rule::Deny),
        rule("browser", "*", Rule::Deny),
    ];
    assert_eq!(
        reconcile(&mixed, true),
        Some(vec![
            rule("read", "*", Rule::Deny),
            rule("browser", "*", Rule::Deny),
            allows[0].clone(),
            allows[1].clone()
        ])
    );
    assert_eq!(reconcile(&[], false), None);
}
