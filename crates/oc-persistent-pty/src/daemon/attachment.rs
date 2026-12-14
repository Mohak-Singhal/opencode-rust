//! A subscription attachment: replay data, the detach handle and the event pump.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{Notify, mpsc};

use crate::frame::{FrameReader, parse_output_frame};
use crate::wire::{Exited, ProcessInfo, Role, StreamEvent, WireResponse, stream_event};

use super::{EventHook, Stream};

/// Replay data returned by `subscribe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    pub requested_offset: u64,
    pub available_offset: u64,
    pub end_offset: u64,
    pub truncated: bool,
    pub data: Vec<u8>,
}

/// Cloneable handle that destroys a subscription socket (`detach()`).
#[derive(Clone, Default)]
pub struct DetachHandle(Arc<DetachState>);

#[derive(Default)]
struct DetachState {
    detached: AtomicBool,
    notify: Notify,
}

impl DetachHandle {
    pub fn detach(&self) {
        if !self.0.detached.swap(true, Ordering::AcqRel) {
            self.0.notify.notify_one();
        }
    }

    pub fn is_detached(&self) -> bool {
        self.0.detached.load(Ordering::Acquire)
    }
}

/// `DaemonAttachment`: the `attached` response plus a not-yet-started event pump.
pub struct DaemonAttachment {
    pub terminal: ProcessInfo,
    pub role: Role,
    pub generation: u64,
    pub replay: Replay,
    pub(super) reader: Option<FrameReader<Stream>>,
    pub(super) handle: DetachHandle,
}

impl DaemonAttachment {
    /// `activate()`: start the pump. Returns `None` if already activated or detached.
    /// The receiver yields live events and closes when the stream ends (after `exited`,
    /// on EOF or error) or after `detach()`.
    pub fn activate(
        &mut self,
        hook: Option<EventHook>,
    ) -> Option<mpsc::UnboundedReceiver<StreamEvent>> {
        if self.handle.is_detached() {
            return None;
        }
        let reader = self.reader.take()?;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(pump(reader, self.handle.clone(), hook, tx));
        Some(rx)
    }

    pub fn detach(&self) {
        self.handle.detach();
        // An unactivated socket is closed when `self` drops; activated pumps watch the handle.
    }

    pub fn detach_handle(&self) -> DetachHandle {
        self.handle.clone()
    }
}

async fn pump(
    mut reader: FrameReader<Stream>,
    handle: DetachHandle,
    hook: Option<EventHook>,
    tx: mpsc::UnboundedSender<StreamEvent>,
) {
    loop {
        if handle.is_detached() {
            break;
        }
        let frame = tokio::select! {
            _ = handle.0.notify.notified() => break,
            frame = reader.next() => frame,
        };
        let Ok(Some(frame)) = frame else { break };
        let event = match parse_output_frame(&frame) {
            Some(Ok(output)) => StreamEvent::Output {
                start: output.start,
                end: output.end,
                data: output.data.to_vec(),
            },
            Some(Err(_)) => break,
            None => match WireResponse::decode(&frame).and_then(stream_event) {
                Ok(Some(event)) => event,
                Ok(None) => continue,
                Err(_) => break,
            },
        };
        let exited = matches!(event, StreamEvent::Exited { .. });
        if let Some(hook) = &hook {
            hook(&event);
        }
        if tx.send(event).is_err() || exited {
            break;
        }
    }
}
