//! Elicitation handlers for shared connections.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use futures::FutureExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::protocol::ElicitationHandler;

use super::Slot;

/// The shared connection's own elicitation handler. Elicitations a request carries reach that request's Location
/// (see [`Pooled::recovering`]). Any other one, which the server could not tie to a request, goes to every holder
/// and the first answer wins; the others are dropped, which cancels their forms.
pub(super) struct Shared {
    pub(super) slot: Weak<Slot>,
}

#[async_trait]
impl ElicitationHandler for Shared {
    async fn create(
        &self,
        server: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let holders = self
            .slot
            .upgrade()
            .map(|slot| slot.holders())
            .unwrap_or_default();
        if holders.is_empty() {
            return Ok(json!({ "action": "cancel" }));
        }
        let asks = holders.into_iter().map(|holder| {
            let (server, params, cancel) = (server.to_string(), params.clone(), cancel.clone());
            async move { holder.elicitation.create(&server, params, cancel).await }.boxed()
        });
        let (result, _, rest) = futures::future::select_all(asks).await;
        drop(rest);
        result
    }

    async fn complete(&self, _server: &str, _elicitation_id: &str) {}
}

/// A Location's elicitation handler for requests through a shared connection: the connection carries the name of
/// the Location that opened it; forms show this Location's.
pub(super) struct Named {
    pub(super) name: String,
    pub(super) elicitation: Arc<dyn ElicitationHandler>,
}

#[async_trait]
impl ElicitationHandler for Named {
    async fn create(
        &self,
        _server: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        self.elicitation.create(&self.name, params, cancel).await
    }

    async fn complete(&self, server: &str, elicitation_id: &str) {
        self.elicitation.complete(server, elicitation_id).await
    }
}

/// A holder without an elicitation handler cancels every form.
pub(super) struct Cancel;

#[async_trait]
impl ElicitationHandler for Cancel {
    async fn create(
        &self,
        _server: &str,
        _params: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        Ok(json!({ "action": "cancel" }))
    }

    async fn complete(&self, _server: &str, _elicitation_id: &str) {}
}
