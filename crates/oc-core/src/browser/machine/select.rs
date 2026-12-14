//! Read-only attachment queries, permission reconciliation and disconnect messages.

use super::*;

/// `reconcileBrowserPermissions`: the session's rules with exactly one set of browser allows (`allow`) or none,
/// every other rule kept in order. `None` when they already are, so a replace writes nothing.
pub fn reconcile(
    current: &[oc_schema::types::PermissionRule],
    allow: bool,
) -> Option<Vec<oc_schema::types::PermissionRule>> {
    use oc_schema::types::Effect as Rule;
    let access = super::super::access(Rule::Allow);
    let mut next: Vec<_> = current
        .iter()
        .filter(|rule| {
            rule.effect != Rule::Allow
                || !access
                    .iter()
                    .any(|a| a.action == rule.action && a.resource == rule.resource)
        })
        .cloned()
        .collect();
    if allow {
        next.extend(access);
    }
    let unchanged = next.len() == current.len()
        && next
            .iter()
            .zip(current)
            .all(|(a, b)| a.action == b.action && a.resource == b.resource && a.effect == b.effect);
    (!unchanged).then_some(next)
}

pub fn is_attached_connection(state: &ConnectionState, session: &str, connection: &str) -> bool {
    !state.disposed
        && matches!(state.sessions.get(session), Some(SessionState::Attached { connection_id, .. }) if connection_id == connection)
}

/// The attempt of the session's attachment with `connection`, attaching or attached.
pub fn select_attachment(state: &ConnectionState, session: &str, connection: &str) -> Option<u64> {
    if state.disposed {
        return None;
    }
    match state.sessions.get(session)? {
        SessionState::Attaching {
            attempt,
            connection_id,
            ..
        }
        | SessionState::Attached {
            attempt,
            connection_id,
            ..
        } if connection_id == connection => Some(*attempt),
        _ => None,
    }
}

pub fn select_pending_command(
    state: &ConnectionState,
    session: &str,
    connection: &str,
    request: &str,
) -> Option<Value> {
    if state.disposed {
        return None;
    }
    match state.sessions.get(session)? {
        SessionState::Attached {
            connection_id,
            pending,
            ..
        } if connection_id == connection => pending
            .iter()
            .find(|(id, _)| id == request)
            .map(|(_, command)| command.clone()),
        _ => None,
    }
}

/// `selectTarget`: the attachment and tab a browser tool call targets, or the error the tool returns.
pub fn select_target(
    state: &ConnectionState,
    session: &str,
    action: &Value,
) -> Result<(String, Option<Value>), String> {
    let entry = if state.disposed {
        None
    } else {
        state.sessions.get(session)
    };
    let (connection_id, browser_state) = match entry {
        None | Some(SessionState::Revoking { .. }) => {
            return Err("[browser.disconnected] No desktop browser is connected to this session. Open this session in the desktop app and wait for it to connect. Then call browser.tabs.list({}). Repeating browser actions while disconnected will not help.".into());
        }
        Some(SessionState::Attaching { .. }) => {
            return Err("[browser.disconnected] The desktop browser is still connecting to this session; no action ran. Call browser.tabs.list({}) once it finishes connecting.".into());
        }
        Some(SessionState::Attached {
            connection_id,
            browser_state,
            ..
        }) => (connection_id, browser_state),
    };
    let tab = match action.get("tabID") {
        None => None,
        Some(id) => {
            let tab = browser_state["tabs"]
                .as_array()
                .and_then(|tabs| tabs.iter().find(|t| t["id"] == *id).cloned());
            if tab.is_none() {
                return Err("[browser.tab_unavailable] This tab is closed or does not belong to the connected session. Call browser.tabs.list({}) and use an exact returned tabID. If no tabs exist, use browser.tabs.open({}). Never substitute a request ID, file ID, or element ref for tabID.".into());
            }
            tab
        }
    };
    Ok((connection_id.clone(), tab))
}

pub(super) fn disconnected_before_dispatch() -> String {
    "[browser.disconnected] The desktop browser disconnected before this action was sent; no action ran. Reconnect this session in the desktop app, then call browser.tabs.list({}).".into()
}

pub fn disconnected_after_dispatch() -> String {
    "[browser.disconnected] Browser connection closed; the action may already have run. Reconnect this session in the desktop app, call browser.tabs.list({}), and inspect the target tab with browser.snapshot({tabID}). Do not repeat clicks, submissions, uploads, or evaluations until their outcome is known.".into()
}

pub(super) fn timed_out(action: &str) -> String {
    format!(
        "[browser.timeout] browser.{action} did not finish within {} seconds; its outcome is unknown. Check the desktop connection, call browser.tabs.list({{}}), and inspect the tab or browser.files.list({{tabID}}) for completed work. Do not blindly repeat a mutating action or start another recording.",
        super::super::REQUEST_TIMEOUT.as_secs()
    )
}
