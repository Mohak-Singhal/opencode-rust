//! Unit tests for `model_transport`.

use super::channel::MAX_QUEUED_BYTES;
use super::*;

#[tokio::test]
async fn budget_is_bounded_and_releases() {
    use std::sync::atomic::Ordering;
    use tokio::time::{Duration, timeout};
    let budget = Budget::new();
    budget.reserve(MAX_QUEUED_BYTES).await;
    assert_eq!(budget.used.load(Ordering::Acquire), MAX_QUEUED_BYTES);
    assert!(
        timeout(Duration::from_millis(50), budget.reserve(1))
            .await
            .is_err(),
        "reserve must block when the budget is exhausted"
    );
    budget.release(MAX_QUEUED_BYTES);
    timeout(Duration::from_millis(500), budget.reserve(1))
        .await
        .expect("reserve completes after release");
    budget.release(1);
    // One message larger than the budget is admitted when empty (explicit, no deadlock).
    budget.reserve(MAX_QUEUED_BYTES * 4).await;
    assert_eq!(budget.used.load(Ordering::Acquire), MAX_QUEUED_BYTES);
}

#[tokio::test]
async fn control_keeps_the_terminal_event() {
    let control = Control::new();
    assert!(control.take().is_none());
    control.set(Err(transport_error(
        "closed",
        TransportOperation::Read,
        WsError::default(),
    )));
    assert!(control.take().is_some(), "the terminal event is delivered");
    assert!(control.take().is_none(), "and taken at most once");
}

#[tokio::test]
async fn control_wakes_a_waiting_consumer() {
    use tokio::time::Duration;
    let control = Control::new();
    let waiter = control.clone();
    let handle = tokio::spawn(async move {
        // Mirror `next_channel_item`'s wake/wait: check, arm, re-check, then await.
        loop {
            if waiter.take().is_some() {
                return true;
            }
            let notified = waiter.notify.notified();
            tokio::pin!(notified);
            if waiter.take().is_some() {
                return true;
            }
            tokio::select! {
                biased;
                _ = &mut notified => continue,
                _ = tokio::time::sleep(Duration::from_secs(5)) => return false,
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    control.set(Err(transport_error(
        "closed",
        TransportOperation::Read,
        WsError::default(),
    )));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("the consumer wakes on the terminal event")
            .unwrap()
    );
}

#[tokio::test]
async fn data_queue_is_bounded_and_releases_the_budget() {
    let (tx, mut rx) = mpsc::channel::<String>(DATA_QUEUE_CAPACITY);
    let budget = Budget::new();
    let bytes = 32usize;
    budget.reserve(bytes).await;
    tx.send("x".repeat(bytes)).await.unwrap();
    let text = rx.recv().await.expect("one message");
    budget.release(text.len());
    use std::sync::atomic::Ordering;
    assert_eq!(budget.used.load(Ordering::Acquire), 0);
}
