//! Priority and bulk lanes for messages sent to a machine worker.

use tokio::sync::mpsc;

use super::wire::{FileCallOp, ToWorker};

pub const BULK_WRITE_THRESHOLD: usize = 16 * 1024;

#[derive(Clone)]
pub struct OutboundSender {
    priority: mpsc::UnboundedSender<ToWorker>,
    bulk: mpsc::UnboundedSender<ToWorker>,
}

pub struct OutboundReceiver {
    priority: mpsc::UnboundedReceiver<ToWorker>,
    bulk: mpsc::UnboundedReceiver<ToWorker>,
}

pub fn channel() -> (OutboundSender, OutboundReceiver) {
    let (priority_tx, priority) = mpsc::unbounded_channel();
    let (bulk_tx, bulk) = mpsc::unbounded_channel();
    (
        OutboundSender {
            priority: priority_tx,
            bulk: bulk_tx,
        },
        OutboundReceiver { priority, bulk },
    )
}

impl OutboundSender {
    pub fn send(&self, message: ToWorker) -> Result<(), ToWorker> {
        if is_bulk(&message) {
            self.bulk.send(message).map_err(|error| error.0)
        } else {
            self.priority.send(message).map_err(|error| error.0)
        }
    }
}

impl OutboundReceiver {
    pub async fn recv(&mut self) -> Option<ToWorker> {
        tokio::select! {
            biased;
            message = self.priority.recv() => message,
            message = self.bulk.recv() => message,
        }
    }
}

fn is_bulk(message: &ToWorker) -> bool {
    match message {
        ToWorker::Fs(call) => match &call.op {
            FileCallOp::Write { bytes, .. } | FileCallOp::Append { bytes, .. } => {
                bytes.len() > BULK_WRITE_THRESHOLD
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_lane_only_contains_large_writes_and_appends() {
        let (send, mut recv) = channel();
        let large = |call| ToWorker::Fs(super::super::wire::FsCall { req: 1, op: call });
        send.send(large(FileCallOp::Write {
            path: "/large".into(),
            bytes: vec![0; BULK_WRITE_THRESHOLD + 1],
        }))
        .unwrap();
        send.send(large(FileCallOp::Append {
            path: "/small".into(),
            bytes: vec![0; BULK_WRITE_THRESHOLD],
        }))
        .unwrap();
        send.send(ToWorker::Release { id: "p".into() }).unwrap();

        assert!(matches!(recv.priority.try_recv(), Ok(ToWorker::Fs(_))));
        assert!(matches!(
            recv.priority.try_recv(),
            Ok(ToWorker::Release { .. })
        ));
        assert!(matches!(recv.bulk.try_recv(), Ok(ToWorker::Fs(_))));
    }

    #[tokio::test]
    async fn priority_message_overtakes_waiting_bulk_message() {
        let (send, mut recv) = channel();
        send.send(ToWorker::Fs(super::super::wire::FsCall {
            req: 1,
            op: FileCallOp::Write {
                path: "/large".into(),
                bytes: vec![0; BULK_WRITE_THRESHOLD + 1],
            },
        }))
        .unwrap();
        send.send(ToWorker::Release { id: "p".into() }).unwrap();

        assert!(matches!(recv.recv().await, Some(ToWorker::Release { .. })));
        assert!(matches!(recv.recv().await, Some(ToWorker::Fs(_))));
    }
}
