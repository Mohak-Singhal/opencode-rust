//! Ticket state for the browser stream WebSocket upgrade (experimental browser tunnel).
//!
//! Tickets are random 256-bit base64url values, bound to one live browser attachment and
//! location. The HTTP upgrade handler consumes them atomically; it never accepts a session
//! identifier or a browser cookie as a substitute for a ticket.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;

pub const DEFAULT_TTL_MS: u64 = 30_000;
pub const MAX_PENDING_TICKETS: usize = 2_048;
pub const STREAM_PROTOCOL_VERSION: u16 = 1;
pub const PATH: &str = "/api/experimental/browser/tunnel";

pub type Location = oc_schema::types::LocationRef;

#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    pub location: Location,
    pub session_id: String,
    pub connection_id: String,
    pub generation: u64,
    pub protocol: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issued {
    pub ticket: String,
    pub expires_in: u64,
    pub protocol: u16,
    pub path: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Upgrade {
    pub ticket: String,
    pub location: Location,
    pub session_id: String,
    pub connection_id: String,
    pub protocol: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueError {
    Disabled,
    Capacity,
    Random,
}

#[derive(Debug, Clone)]
struct Entry {
    binding: Binding,
    expires_at_ms: u64,
    attachment_key: (String, String, u64),
}

#[derive(Default)]
struct State {
    tickets: HashMap<String, Entry>,
    by_attachment: HashMap<(String, String, u64), HashSet<String>>,
}

/// Process-wide service can be shared by browser attachments and the HTTP upgrade route.
/// Callers pass monotonic milliseconds, allowing deterministic expiry tests and avoiding wall-clock jumps.
pub struct Gateway {
    ttl_ms: u64,
    state: Mutex<State>,
    random: SystemRandom,
}

impl Default for Gateway {
    fn default() -> Self {
        Self::new(DEFAULT_TTL_MS)
    }
}

impl Gateway {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms: ttl_ms.max(1_000),
            state: Mutex::new(State::default()),
            random: SystemRandom::new(),
        }
    }

    /// Monotonic process-relative milliseconds, suitable for passing to `issue`/`consume`.
    pub fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START
            .get_or_init(Instant::now)
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128) as u64
    }

    pub fn issue(&self, binding: Binding, now_ms: u64) -> Result<Issued, IssueError> {
        let mut state = self.state.lock();
        sweep(&mut state, now_ms);
        if state.tickets.len() >= MAX_PENDING_TICKETS {
            return Err(IssueError::Capacity);
        }
        let mut bytes = [0u8; 32];
        self.random
            .fill(&mut bytes)
            .map_err(|_| IssueError::Random)?;
        let ticket = URL_SAFE_NO_PAD.encode(bytes);
        let attachment_key = (
            binding.session_id.clone(),
            binding.connection_id.clone(),
            binding.generation,
        );
        let expires_at_ms = now_ms.saturating_add(self.ttl_ms);
        state.tickets.insert(
            ticket.clone(),
            Entry {
                binding: binding.clone(),
                expires_at_ms,
                attachment_key: attachment_key.clone(),
            },
        );
        state
            .by_attachment
            .entry(attachment_key)
            .or_default()
            .insert(ticket.clone());
        Ok(Issued {
            ticket,
            expires_in: self.ttl_ms.saturating_add(999) / 1_000,
            protocol: binding.protocol,
            path: PATH,
        })
    }

    /// Feature-gated issuance used by the authenticated browser RPC surface.
    pub fn issue_if_enabled(
        &self,
        enabled: bool,
        binding: Binding,
        now_ms: u64,
    ) -> Result<Issued, IssueError> {
        if !enabled {
            return Err(IssueError::Disabled);
        }
        self.issue(binding, now_ms)
    }

    /// A mismatch does not consume a live ticket, so the rightful attachment can still use it.
    /// A matching consume removes it while holding the lock, making concurrent replays impossible.
    pub fn consume(&self, input: &Upgrade, now_ms: u64) -> Option<Binding> {
        let mut state = self.state.lock();
        let entry = state.tickets.get(&input.ticket)?.clone();
        if entry.expires_at_ms <= now_ms {
            remove(&mut state, &input.ticket);
            return None;
        }
        if entry.binding.location != input.location
            || entry.binding.session_id != input.session_id
            || entry.binding.connection_id != input.connection_id
            || entry.binding.protocol != input.protocol
        {
            return None;
        }
        remove(&mut state, &input.ticket).map(|entry| entry.binding)
    }

    pub fn revoke_attachment(&self, session_id: &str, connection_id: &str, generation: u64) {
        let mut state = self.state.lock();
        let key = (session_id.to_owned(), connection_id.to_owned(), generation);
        let tickets = state.by_attachment.get(&key).cloned().unwrap_or_default();
        for ticket in tickets {
            remove(&mut state, &ticket);
        }
    }

    pub fn pending(&self) -> usize {
        self.state.lock().tickets.len()
    }
}

fn remove(state: &mut State, ticket: &str) -> Option<Entry> {
    let entry = state.tickets.remove(ticket)?;
    if let Some(tickets) = state.by_attachment.get_mut(&entry.attachment_key) {
        tickets.remove(ticket);
        if tickets.is_empty() {
            state.by_attachment.remove(&entry.attachment_key);
        }
    }
    Some(entry)
}

fn sweep(state: &mut State, now_ms: u64) {
    let expired: Vec<String> = state
        .tickets
        .iter()
        .filter_map(|(ticket, entry)| (entry.expires_at_ms <= now_ms).then_some(ticket.clone()))
        .collect();
    for ticket in expired {
        remove(state, &ticket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(generation: u64) -> Binding {
        Binding {
            location: Location {
                directory: "/work/a".into(),
                workspace_id: Some("wrk_1".into()),
            },
            session_id: "ses_1".into(),
            connection_id: "conn_1".into(),
            generation,
            protocol: STREAM_PROTOCOL_VERSION,
        }
    }

    fn upgrade(ticket: String) -> Upgrade {
        Upgrade {
            ticket,
            location: Location {
                directory: "/work/a".into(),
                workspace_id: Some("wrk_1".into()),
            },
            session_id: "ses_1".into(),
            connection_id: "conn_1".into(),
            protocol: STREAM_PROTOCOL_VERSION,
        }
    }

    #[test]
    fn tickets_are_256_bit_base64url_and_single_use() {
        let gateway = Gateway::default();
        let issued = gateway.issue(binding(1), 100).unwrap();
        assert_eq!(issued.ticket.len(), 43);
        assert!(
            issued
                .ticket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        );
        assert_eq!(issued.expires_in, 30);
        assert_eq!(issued.protocol, 1);
        assert_eq!(issued.path, PATH);
        let input = upgrade(issued.ticket);
        assert_eq!(gateway.consume(&input, 101), Some(binding(1)));
        assert_eq!(gateway.consume(&input, 101), None);
        assert_eq!(gateway.pending(), 0);
    }

    #[test]
    fn expiration_and_attachment_revocation_are_enforced() {
        let gateway = Gateway::default();
        let expired = gateway.issue(binding(1), 0).unwrap();
        assert_eq!(gateway.consume(&upgrade(expired.ticket), 30_000), None);
        let live = gateway.issue(binding(2), 30_001).unwrap();
        gateway.revoke_attachment("ses_1", "conn_1", 2);
        assert_eq!(gateway.consume(&upgrade(live.ticket), 30_002), None);
    }

    #[test]
    fn binding_mismatch_does_not_burn_ticket() {
        let gateway = Gateway::default();
        let issued = gateway.issue(binding(1), 0).unwrap();
        let mut wrong = upgrade(issued.ticket.clone());
        wrong.session_id = "ses_other".into();
        assert_eq!(gateway.consume(&wrong, 1), None);
        assert_eq!(
            gateway.consume(&upgrade(issued.ticket), 1),
            Some(binding(1))
        );
    }

    #[test]
    fn capacity_is_bounded_after_expired_entries_are_swept() {
        let gateway = Gateway::default();
        for n in 0..MAX_PENDING_TICKETS {
            let mut b = binding(n as u64);
            b.connection_id = format!("conn-{n}");
            gateway.issue(b, 0).unwrap();
        }
        assert_eq!(gateway.pending(), MAX_PENDING_TICKETS);
        assert_eq!(gateway.issue(binding(9_000), 1), Err(IssueError::Capacity));
        assert!(gateway.issue(binding(9_000), 30_000).is_ok());
        assert_eq!(gateway.pending(), 1);
    }

    #[test]
    fn feature_off_does_not_mint_a_ticket() {
        let gateway = Gateway::default();
        assert_eq!(
            gateway.issue_if_enabled(false, binding(1), 0),
            Err(IssueError::Disabled)
        );
        assert_eq!(gateway.pending(), 0);
    }
}
