//! App construction and async-plumbing helpers (second `impl App` block).

use super::*;

impl App {
    /// Test/headless constructor.
    pub fn headless(opts: TuiOptions, config: Config) -> App {
        let (tx, _rx) = unbounded_channel();
        App::new(opts, config, tx)
    }

    // ---- async plumbing ----------------------------------------------------

    pub fn spawn<T: Send + 'static>(
        &self,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
        then: impl FnOnce(&mut App, anyhow::Result<T>) + Send + 'static,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let tx = self.tx.clone();
        handle.spawn(async move {
            let r = fut.await;
            let _ = tx.send(AppMsg::Apply(Box::new(move |app| then(app, r))));
        });
    }

    /// Spawn a request whose errors become error toasts.
    pub fn call<T: Send + 'static>(
        &self,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
        ok: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        self.spawn(fut, move |app, r| match r {
            Ok(v) => ok(app, v),
            Err(e) => app.toast_error(&e),
        });
    }

    pub fn toast(&mut self, t: Toast) {
        if self.toast.is_some() && !self.toast_queue.is_empty() {
            self.toast_queue.push(t);
            return;
        }
        let mut t = t;
        t.shown = Some(Instant::now());
        self.toast = Some(t);
        self.dirty = true;
    }

    pub fn toast_error(&mut self, e: &anyhow::Error) {
        self.toast(Toast::new("error", error_message(e)));
    }

    pub fn info(&mut self, msg: &str) {
        self.toast(Toast::new("info", msg));
    }
}
