//! `experimental.server.pair` (v2.4.6 #68919): the statement that turns off remote access.

use super::{Statement, remote_access_denied};
use crate::schema::{PolicyAction, PolicyEffect};

fn statement(resource: &str, effect: PolicyEffect, message: &str) -> Statement {
    Statement {
        action: PolicyAction::ExperimentalServerPair,
        resource: resource.into(),
        effect,
        message: message.into(),
    }
}

#[test]
fn a_deny_for_every_resource_turns_remote_access_off() {
    let deny = statement("*", PolicyEffect::Deny, "Blocked by configuration policy");
    assert_eq!(
        remote_access_denied(std::slice::from_ref(&deny)).as_deref(),
        Some("Blocked by configuration policy: remote access is turned off")
    );
    // The organization behind a Console document names itself.
    let org = statement("*", PolicyEffect::Deny, "Blocked by Acme's policy");
    assert_eq!(
        remote_access_denied(&[org]).as_deref(),
        Some("Blocked by Acme's policy: remote access is turned off")
    );
    // The last match wins.
    let allow = statement("*", PolicyEffect::Allow, "Blocked by configuration policy");
    assert_eq!(remote_access_denied(&[deny, allow]), None);
    assert_eq!(remote_access_denied(&[]), None);
}

#[test]
fn the_action_parses_from_config() {
    assert_eq!(
        PolicyAction::parse("experimental.server.pair"),
        Some(PolicyAction::ExperimentalServerPair)
    );
}
