//! Per-session channel executor binding (extracted from
//! `model_transport.rs`; used by `SessionModelTransport::bind` there).

use std::sync::Arc;

use futures::StreamExt;
use oc_ai::route::websocket::{ChannelExchange, ChannelExecution, ChannelExecutor};
use parking_lot::Mutex;

use super::{IdleTimeout, Interceptor, SessionModelTransport};

pub(super) struct Bound {
    pub(super) transport: Arc<SessionModelTransport>,
    pub(super) session_id: String,
    pub(super) interceptor: Option<Arc<dyn Interceptor>>,
    pub(super) idle: IdleTimeout,
}

/// Completion callback slot shared with the frame stream.
pub(super) type CompletionSlot = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl ChannelExecutor for Bound {
    fn execute(&self, exchange: ChannelExchange) -> ChannelExecution {
        let owner = self.transport.state(&self.session_id);
        let transport = self.transport.clone();
        let (interceptor, idle) = (self.interceptor.clone(), self.idle);
        let completion: CompletionSlot = Arc::default();
        let slot = completion.clone();
        let frames = async_stream::stream! {
            // Exchanges of one session run one at a time; the lock is held until the frames end.
            let _lock = owner.lock.clone().lock_owned().await;
            match transport.start(&owner, exchange, interceptor, idle).await {
                Ok(started) => {
                    *slot.lock() = Some(started.complete);
                    let mut frames = started.frames;
                    while let Some(item) = frames.next().await {
                        yield item;
                    }
                }
                Err(error) => yield Err(error),
            }
        };
        ChannelExecution {
            frames: Box::pin(frames),
            complete: Box::new(move || {
                if let Some(complete) = completion.lock().take() {
                    complete();
                }
            }),
        }
    }
}
