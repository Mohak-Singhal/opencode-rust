//! v2.4.6 `fix(core): run a resume that arrives while its session settles` (#68568); upstream
//! `test/session-run-coordinator.test.ts` "a resume during terminal settlement runs fresh instead of joining the
//! settled execution".

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::coordinator::{Coordinator, DrainError, Driver, Exit, Reason};
use crate::inbox::Scope;

#[derive(Default)]
struct Hooks {
    forces: Mutex<Vec<bool>>,
    settled: Mutex<u32>,
    settling: Notify,
    release: Notify,
}

#[async_trait]
impl Driver for Hooks {
    async fn started(&self, _key: &str) {}
    async fn drain(
        &self,
        _key: &str,
        force: bool,
        _scope: Scope,
        _cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        self.forces.lock().push(force);
        Ok(())
    }
    async fn settled(&self, _key: &str, _exit: &Exit, _reason: Option<Reason>) {
        let first = {
            let mut n = self.settled.lock();
            *n += 1;
            *n == 1
        };
        if first {
            self.settling.notify_one();
            self.release.notified().await;
        }
    }
}

#[tokio::test]
async fn a_resume_during_terminal_settlement_runs_fresh_instead_of_joining_the_settled_execution() {
    let hooks = Arc::new(Hooks::default());
    let coordinator = Coordinator::new(hooks.clone());
    coordinator.wake("session", Scope::Input);
    hooks.settling.notified().await;
    let resumed = {
        let coordinator = coordinator.clone();
        tokio::spawn(async move { coordinator.run("session").await })
    };
    tokio::task::yield_now().await;
    // Let the resume reach the settling execution before it is released.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    hooks.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), resumed)
        .await
        .expect("resume settles")
        .unwrap();
    assert_eq!(*hooks.forces.lock(), vec![false, true]);
    assert_eq!(*hooks.settled.lock(), 2);
}
