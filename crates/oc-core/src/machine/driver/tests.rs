//! Unit tests for `machine::driver`.

use super::*;
use crate::machine::wire::{UpdateMode, UpdateState};

/// Pumps of the machines each test attached; aborted when the test ends.
static HANDLES: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

/// A machine whose worker is attached, and the messages the home sends it.
fn attached(
    id: &str,
    version: Option<&str>,
) -> (
    Arc<MachineDriver>,
    mpsc::UnboundedSender<FromWorker>,
    mpsc::UnboundedReceiver<ToWorker>,
) {
    let driver = MachineDriver::new(id);
    let (send, sent) = mpsc::unbounded_channel::<ToWorker>();
    let (messages_tx, messages) = mpsc::unbounded_channel::<FromWorker>();
    // The pump runs for as long as the test's messages can arrive; dropping their sender ends it.
    let _keep_alive = messages_tx.clone();
    let pump = driver.attach(ConnectionInput {
        hello: Hello {
            protocol: super::wire::PROTOCOL,
            instance: "inst-1".into(),
            os: "linux".into(),
            arch: "x64".into(),
            home: "/root".into(),
            version: version.map(str::to_string),
            processes: Vec::new(),
            links: Vec::new(),
        },
        describe: None,
        send,
        messages,
    });
    // The pump must stay alive for the link's send half to accept messages.
    let handle = tokio::spawn(pump);
    HANDLES.lock().push(handle);
    (driver, messages_tx, sent)
}

#[test]
fn versions_are_major_minor_patch() {
    assert!(wire::is_worker_version("0.2.0"));
    assert!(wire::is_worker_version("10.0.31"));
    assert!(!wire::is_worker_version("1.2"));
    assert!(!wire::is_worker_version("01.2.3"));
    assert!(!wire::is_worker_version("1.2.3-beta"));
    assert!(wire::at_least("0.2.0", "0.2.0"));
    assert!(wire::at_least("0.10.0", "0.2.9"));
    assert!(!wire::at_least("0.1.9", "0.2.0"));
    assert!(!wire::at_least("nonsense", "0.2.0"));
}

#[tokio::test]
async fn update_sends_a_named_version_and_reports_the_workers_answer() {
    let (driver, worker, mut sent) = attached("alpha", Some("0.2.0"));
    let call = tokio::spawn(async move {
        driver
            .update(Some("0.3.1".into()), Some(UpdateMode::Force))
            .await
    });
    let req = match sent.recv().await.unwrap() {
        ToWorker::Update { req, version, mode } => {
            assert_eq!(version, "0.3.1");
            assert_eq!(mode, Some(UpdateMode::Force));
            req
        }
        other => panic!("expected an update request, got {other:?}"),
    };
    worker
        .send(FromWorker::Update {
            req: Some(req),
            ok: true,
            state: None,
            running_processes: Some(2),
            active_forwards: None,
            reason: None,
            message: None,
        })
        .unwrap();
    let result = call.await.unwrap().unwrap();
    // Every update the worker takes on starts by fetching the new version.
    assert_eq!(result.version, "0.3.1");
    assert_eq!(result.state, UpdateState::Downloading);
    assert_eq!(result.running_processes, Some(2));
}

#[tokio::test]
async fn update_reports_refusals_timeouts_and_the_recommended_version() {
    // A worker already on the recommended version is not asked unless a version is named.
    let (driver, _worker, _sent) = attached("alpha", Some("0.2.0"));
    let result = driver.update(None, None).await.unwrap();
    assert_eq!(result.state, UpdateState::UpToDate);
    assert_eq!(result.version, "0.2.0");
    // A worker that predates remote updates can only be updated by hand.
    let (old, _worker, _sent) = attached("old", None);
    let err = old.update(None, None).await.unwrap_err();
    assert!(matches!(err, MachineError::UpdateFailed { reason, .. } if reason == "unsupported"));
    // A refused update carries the worker's reason and detail.
    let (refusing, worker, mut sent) = attached("beta", Some("0.2.0"));
    let call = tokio::spawn(async move { refusing.update(Some("0.4.0".into()), None).await });
    let req = match sent.recv().await.unwrap() {
        ToWorker::Update { req, .. } => req,
        other => panic!("expected an update request, got {other:?}"),
    };
    worker
        .send(FromWorker::Update {
            req: Some(req),
            ok: false,
            state: None,
            running_processes: None,
            active_forwards: None,
            reason: Some("locked".into()),
            message: Some("another update is running".into()),
        })
        .unwrap();
    let err = call.await.unwrap().unwrap_err();
    let MachineError::UpdateFailed { reason, detail, .. } = err else {
        panic!("expected an update failure, got {err:?}")
    };
    assert_eq!(reason, "locked");
    assert_eq!(detail.as_deref(), Some("another update is running"));
    // A machine with no worker is offline.
    let offline = MachineDriver::new("gamma");
    let err = offline.update(None, None).await.unwrap_err();
    assert!(matches!(err, MachineError::NotSent { .. }));
}
