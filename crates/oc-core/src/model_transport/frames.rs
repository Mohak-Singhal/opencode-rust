//! The frame stream of one exchange over a session's WebSocket.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures::StreamExt;
use oc_ai::error::TransportOperation;
use oc_ai::route::websocket::{
    ChannelCreate, ChannelDriver, ChannelObservation, FrameStream, WsError, transport_error,
};

use super::channel::{
    Channel, ExchangeGuard, Owner, PROVIDER_OBSERVED, Received, TERMINAL, next_channel_item,
    too_large,
};
use super::{IdleTimeout, Interceptor};

/// What an exchange's frame stream owns once its request is sent.
pub(super) struct ExchangeFrames {
    pub(super) guard: ExchangeGuard,
    pub(super) http_fallback: Box<dyn FnOnce() -> FrameStream + Send>,
    pub(super) owner: Arc<Owner>,
    pub(super) channel: Arc<Channel>,
    pub(super) idle: IdleTimeout,
    pub(super) url: String,
    pub(super) delivery: Arc<AtomicU8>,
    pub(super) interceptor: Option<Arc<dyn Interceptor>>,
    pub(super) driver: Box<dyn ChannelDriver>,
    pub(super) create: ChannelCreate,
    pub(super) token: u64,
}

/// Reads the exchange's frames until its terminal frame: each one passes the interceptor and the driver, a
/// terminal completion stages its checkpoint, and a request too large for the socket replays over HTTP.
pub(super) fn exchange_frames(parts: ExchangeFrames) -> FrameStream {
    let ExchangeFrames {
        guard,
        http_fallback,
        owner: frame_owner,
        channel: frame_channel,
        idle,
        url,
        delivery,
        interceptor,
        mut driver,
        create,
        token,
    } = parts;
    Box::pin(async_stream::stream! {
        let mut guard = guard;
        let mut http_fallback = Some(http_fallback);
        let (owner, channel) = (frame_owner, frame_channel);
        loop {
            let next = match idle.duration() {
                Some(limit) => {
                    tokio::time::timeout(limit, next_channel_item(&mut guard))
                        .await
                        .ok()
                }
                None => Some(next_channel_item(&mut guard).await),
            };
            let item = match next {
                None => Err(transport_error(
                    "Timed out waiting for WebSocket data",
                    TransportOperation::Read,
                    WsError {
                        url: Some(&url),
                        code: Some("idle-timeout"),
                        phase: Some("receive"),
                        delivery: Some(if delivery.load(Ordering::SeqCst) == PROVIDER_OBSERVED { "accepted" } else { "ambiguous" }),
                        ..Default::default()
                    },
                )),
                Some(Received::Closed) => break,
                // Out-of-band close/poison errors are delivered as a terminal error.
                Some(Received::Control(item)) => item,
                Some(Received::Data(text)) => {
                    guard.budget.release(text.len());
                    Ok(text)
                }
            };
            let frame = match item {
                Ok(frame) => match &interceptor {
                    Some(i) => i.receive(frame).await.map_err(|m| transport_error(m, TransportOperation::Read, WsError { phase: Some("receive"), ..Default::default() })),
                    None => Ok(frame),
                },
                Err(error) => Err(error),
            };
            let observation = frame.and_then(|frame| driver.observe(&create, &frame));
            let observation = match observation {
                Ok(observation) => observation,
                Err(error) => {
                    guard.ensure();
                    if too_large(&error) {
                        owner.state.lock().http_fallback = true;
                        tracing::warn!(sessionTransport = "websocket", phase = "close", delivery = "rejected", "session websocket request too large; using http");
                        if let Some(f) = http_fallback.take() {
                            let mut frames = f();
                            while let Some(item) = frames.next().await {
                                yield item;
                            }
                        }
                        return;
                    }
                    yield Err(error);
                    return;
                }
            };
            let terminal = observation.is_terminal();
            if terminal {
                guard.terminal = Some(observation.type_name());
                delivery.store(TERMINAL, Ordering::SeqCst);
                let staged = match &observation {
                    ChannelObservation::Completed { checkpoint: Some(checkpoint), .. } => Some(checkpoint.clone()),
                    _ => None,
                };
                let mut c = channel.state.lock();
                match staged {
                    Some(checkpoint) => c.pending = Some((token, checkpoint)),
                    None => c.checkpoint = None,
                }
            }
            match observation.into_frame() {
                Ok(frame) => {
                    yield Ok(frame);
                    if terminal {
                        guard.ensure();
                        return;
                    }
                }
                Err(error) => {
                    guard.ensure();
                    yield Err(error);
                    return;
                }
            }
        }
        guard.ensure();
    })
}
