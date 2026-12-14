//! `session.*` operations (`packages/server/src/handlers/session.ts` over `core/src/session.ts`).
//!
//! The `impl Engine` session methods are split by concern into the submodules below; the shared
//! error mapping, inbox delivery conversion and active-drain map stay here.

mod commands;
mod inbox;
mod lifecycle;
mod messages;
mod prompt;
mod revert;

use oc_core::session::SessionError;
use oc_schema::event::Delivery;
use oc_server::{ApiError, generated as api};
use serde_json::{Map, Value, json};

use crate::util::defect_chain;

pub use messages::{decode_media_message, decode_message};

/// `Session.NotFoundError` / anything else → API error.
pub fn session_error(e: SessionError) -> ApiError {
    match e {
        SessionError::NotFound(id) => ApiError::session_not_found(id),
        SessionError::PromptConflict(id) => ApiError::conflict(
            format!("Prompt message ID conflicts with an existing durable record: {id}"),
            Some(id),
        ),
        SessionError::Other(e) => defect_chain(e),
    }
}

fn delivery(d: Option<api::SessionInboxDelivery>) -> Option<Delivery> {
    d.map(|d| match d {
        api::SessionInboxDelivery::Steer => Delivery::Steer,
        api::SessionInboxDelivery::Queue => Delivery::Queue,
    })
}

/// `{type:"running"}` map of active drains.
pub fn active_map(ids: Vec<String>) -> Map<String, Value> {
    ids.into_iter()
        .map(|id| (id, json!({"type": "running"})))
        .collect()
}
