//! Pending-input inbox reads and edits (`session.inbox.*`).

use oc_core::inbox::{self, Scope};
use oc_schema::event::Delivery;
use oc_server::{ApiError, generated as api};
use serde_json::Value;

use crate::engine::Engine;
use crate::util::{defect, defect_chain, from_json, is_lifecycle_conflict};

use super::delivery;
use super::messages::encode_with_refs;

impl Engine {
    /// `inboxWithRefs`; `None` when the session's location keeps media inline.
    pub async fn inbox_list_media(&self, id: &str) -> Result<Option<Vec<Value>>, ApiError> {
        let session = self.session(id)?;
        if !self.media_blob_for(&session).await {
            return Ok(None);
        }
        let (rows, meta) = inbox::list_with_refs(&self.app.bus, id).map_err(defect)?;
        rows.iter()
            .map(|r| {
                if r.kind != "user" {
                    let typed: api::SessionInboxInfo = from_json(r.to_api())?;
                    return serde_json::to_value(typed).map_err(|e| defect(e.to_string()));
                }
                encode_with_refs::<api::SessionInboxInfo>(r.to_api(), "/payload/files", &meta)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    pub fn inbox_list(&self, id: &str) -> Result<Vec<api::SessionInboxInfo>, ApiError> {
        self.session(id)?;
        inbox::list(&self.app.bus, id)
            .map_err(defect)?
            .iter()
            .map(|r| from_json(r.to_api()))
            .collect()
    }

    pub async fn inbox_cancel(&self, id: &str, inbox_id: &str) -> Result<(), ApiError> {
        let session = self.session(id)?;
        match inbox::cancel(&self.app.bus, &self.app.sessions.locks, id, inbox_id).await {
            Ok(()) => {
                // Recheck held sessions / child subagents when a blocking pending inbox row is cancelled (#71864).
                if session.parent_id.is_some()
                    && inbox::next_promotable(&self.app.bus, id, Scope::Input)
                        .ok()
                        .flatten()
                        .is_some()
                {
                    self.wake(id, Scope::Input);
                }
                Ok(())
            }
            Err(e) if is_lifecycle_conflict(&e) => {
                self.session(id)?;
                Ok(())
            }
            Err(e) => Err(defect_chain(e)),
        }
    }

    pub async fn inbox_update(
        &self,
        id: &str,
        inbox_id: &str,
        to: api::SessionInboxDelivery,
    ) -> Result<(), ApiError> {
        self.session(id)?;
        let d = delivery(Some(to)).expect("delivery(Some(_)) always returns Some");
        match inbox::set_delivery(&self.app.bus, &self.app.sessions.locks, id, inbox_id, d).await {
            Ok(()) => {}
            Err(e) if is_lifecycle_conflict(&e) => {
                self.session(id)?;
                let name = if d == Delivery::Steer {
                    "steer"
                } else {
                    "queue"
                };
                return Err(ApiError::conflict(
                    format!("Pending input cannot change to {name}: {inbox_id}"),
                    Some(inbox_id.to_string()),
                ));
            }
            Err(e) => return Err(defect_chain(e)),
        }
        if d == Delivery::Steer {
            self.wake(id, Scope::Input);
        }
        Ok(())
    }
}
