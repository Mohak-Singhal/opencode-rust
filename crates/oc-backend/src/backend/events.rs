//! Event subscription endpoint (`event.subscribe`).

use futures::StreamExt;
use oc_server::{ApiError, EventSubscribeRequest, EventSubscription, RequestContext};
use serde_json::Value;

use crate::engine::Engine;

impl Engine {
    pub(super) async fn event_subscribe_inherent(
        &self,
        _ctx: &RequestContext,
        _req: EventSubscribeRequest,
    ) -> Result<EventSubscription, ApiError> {
        let rx = self.app.bus.subscribe();
        let stream = futures::stream::unfold(rx, |mut rx| async move {
            match rx.recv().await {
                Ok(env) => Some((serde_json::to_value(&*env).unwrap_or(Value::Null), rx)),
                // A lagging subscriber is dropped (volatile feed): end the response.
                Err(_) => None,
            }
        });
        Ok(EventSubscription::Stream(stream.boxed()))
    }
}
