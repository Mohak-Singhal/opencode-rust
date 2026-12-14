//! `machine.ts` (2.2.7): the browser plugin's attachments as a pure state machine. The driver in
//! [`super::Browsers`] feeds it one event at a time and performs the effects it returns, in order.
//!
//! Each session has at most one attachment. Attaching first grants the session the browser rules
//! (a permission sync); only once that write settled does the desktop receive `attached` and may commands
//! run. Detaching (or a move, a deletion, the plugin's disposal) revokes them. A sync is never interleaved
//! with another one of the same session: a grant waits for a revoke still in flight, and a grant that
//! settles after its attachment closed is revoked again.

use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::BrowserResult;

/// How long one permission sync (`session.get` and, when needed, `session.update`) may take.
pub const PERMISSION_SYNC_TIMEOUT: Duration = Duration::from_secs(10);

/// The one permission sync in flight for a session: grant (`allow`) or revoke the browser rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSync {
    pub attempt: u64,
    pub allow: bool,
}

/// One session's attachment.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    /// The desktop called `attach` as `attempt`; its grant runs after any revoke in flight (`sync`).
    Attaching {
        attempt: u64,
        connection_id: String,
        sync: PermissionSync,
    },
    /// The session allows the browser and the desktop received `attached`; commands run.
    Attached {
        attempt: u64,
        connection_id: String,
        browser_state: Value,
        pending: Vec<(String, Value)>,
    },
    /// No attachment; `sync` settles, then a revoke follows unless the session was deleted.
    Revoking { sync: PermissionSync, deleted: bool },
}

/// Every attachment of the plugin. Once `disposed`, only revokes still draining remain.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionState {
    pub disposed: bool,
    pub next_attempt: u64,
    pub sessions: IndexMap<String, SessionState>,
}

impl Default for ConnectionState {
    fn default() -> Self {
        ConnectionState {
            disposed: false,
            next_attempt: 1,
            sessions: IndexMap::new(),
        }
    }
}

/// How an `attach` call ends: its result, or `unavailable` when the grant failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Closed,
    Replaced,
    Unavailable,
}

/// How a permission sync ended.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncResult {
    Synced,
    Failed(String),
    TimedOut,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `attempt` is the state's `next_attempt`, read when the driver registered the attachment's handle.
    AttachStarted {
        session: String,
        attempt: u64,
        connection: String,
    },
    /// The `attach` call ended on the desktop's side (disconnect or interrupt).
    AttachClosed {
        session: String,
        attempt: u64,
    },
    Permissions {
        session: String,
        attempt: u64,
        result: SyncResult,
    },
    StateUpdated {
        session: String,
        connection: String,
        state: Value,
    },
    RequestStarted {
        session: String,
        connection: String,
        request: String,
        command: Value,
    },
    RequestSettled {
        session: String,
        connection: String,
        request: String,
        outcome: Result<BrowserResult, String>,
    },
    RequestTimedOut {
        session: String,
        connection: String,
        request: String,
    },
    /// The tool call that started the request was interrupted.
    RequestCancelled {
        session: String,
        connection: String,
        request: String,
    },
    SessionMoved {
        session: String,
    },
    SessionDeleted {
        session: String,
    },
    Disposed,
}

impl Event {
    fn session(&self) -> &str {
        match self {
            Event::AttachStarted { session, .. }
            | Event::AttachClosed { session, .. }
            | Event::Permissions { session, .. }
            | Event::StateUpdated { session, .. }
            | Event::RequestStarted { session, .. }
            | Event::RequestSettled { session, .. }
            | Event::RequestTimedOut { session, .. }
            | Event::RequestCancelled { session, .. }
            | Event::SessionMoved { session }
            | Event::SessionDeleted { session } => session,
            Event::Disposed => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    SyncPermissions {
        session: String,
        attempt: u64,
        allow: bool,
    },
    /// Disposes the attachment's tunnels and ends its `attach` call with `outcome`.
    CloseAttachment { attempt: u64, outcome: Outcome },
    /// A `rpc.experimental.browser.control` event.
    EmitControl(Value),
    SettleRequest {
        request: String,
        settlement: Result<BrowserResult, String>,
    },
    Warn {
        message: String,
        error: Option<String>,
    },
    /// The disposed plugin has no revoke left in flight.
    NotifyDrained,
}

struct Step {
    entry: Option<SessionState>,
    next_attempt: u64,
    effects: Vec<Effect>,
}

/// `transitionConnection`: applies `event` to `state` and returns the effects to perform, in order.
pub fn transition(state: &mut ConnectionState, event: Event) -> Vec<Effect> {
    if event == Event::Disposed {
        return dispose(state);
    }
    // A request whose attachment closed or was replaced after the tool picked it was never sent.
    if let Event::RequestStarted {
        session,
        connection,
        request,
        ..
    } = &event
        && !is_attached_connection(state, session, connection)
    {
        return vec![Effect::SettleRequest {
            request: request.clone(),
            settlement: Err(disconnected_before_dispatch()),
        }];
    }
    let session = event.session().to_string();
    let entry = state.sessions.get(&session).cloned();
    let step = if state.disposed {
        match entry {
            Some(SessionState::Revoking { sync, deleted }) => {
                transition_revoking(sync, deleted, &event, state.next_attempt)
            }
            _ => None,
        }
    } else {
        transition_session(entry, &event, state.next_attempt)
    };
    let Some(step) = step else { return vec![] };
    match step.entry {
        Some(entry) => {
            state.sessions.insert(session, entry);
        }
        None => {
            state.sessions.shift_remove(&session);
        }
    }
    state.next_attempt = step.next_attempt;
    let mut effects = step.effects;
    if state.disposed && state.sessions.is_empty() {
        effects.push(Effect::NotifyDrained);
    }
    effects
}

fn transition_session(entry: Option<SessionState>, event: &Event, next: u64) -> Option<Step> {
    if let Event::AttachStarted {
        session,
        attempt,
        connection,
    } = event
    {
        return attach(entry, session, *attempt, connection, next);
    }
    match entry? {
        SessionState::Revoking { sync, deleted } => transition_revoking(sync, deleted, event, next),
        SessionState::Attaching {
            attempt,
            connection_id,
            sync,
        } => transition_attaching(attempt, connection_id, sync, event, next),
        SessionState::Attached {
            attempt,
            connection_id,
            browser_state,
            pending,
        } => transition_attached(attempt, connection_id, browser_state, pending, event, next),
    }
}

mod attach;
mod attached;
mod revoke;
mod select;

use self::attach::{attach, closing, transition_attaching};
use self::attached::{fail_pending, revoke_attached, settle_request, transition_attached};
use self::revoke::{dispose, sync_warning, transition_revoking};
pub use self::select::{
    disconnected_after_dispatch, is_attached_connection, reconcile, select_attachment,
    select_pending_command, select_target,
};
use self::select::{disconnected_before_dispatch, timed_out};

#[cfg(test)]
mod tests;
