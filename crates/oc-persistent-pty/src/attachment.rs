//! Attachments and event streams over a terminal's output.

use super::*;

/// Attach parameters (`persistentPty.connect` query).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachInput {
    pub cursor: u64,
    pub attachment_id: String,
    pub role: Role,
    pub takeover: bool,
}

/// A live attachment (`PersistentPty.Attachment`).
pub struct Attachment {
    pub info: Info,
    pub role: Role,
    pub generation: u64,
    pub replay: Replay,
    inner: daemon::DaemonAttachment,
    hook: daemon::EventHook,
}

impl Attachment {
    /// Start delivering live events (`activate()`). `None` if already activated or detached.
    /// The stream ends after `exited`, on daemon EOF/error, or after [`Attachment::detach`].
    pub fn activate(&mut self) -> Option<EventStream> {
        self.inner
            .activate(Some(self.hook.clone()))
            .map(|rx| EventStream { rx })
    }

    /// Destroy the subscription socket (`detach()`).
    pub fn detach(&self) {
        self.inner.detach();
    }

    pub fn detach_handle(&self) -> DetachHandle {
        self.inner.detach_handle()
    }
}

/// Live events of an activated attachment.
pub struct EventStream {
    rx: mpsc::UnboundedReceiver<StreamEvent>,
}

impl EventStream {
    pub async fn recv(&mut self) -> Option<StreamEvent> {
        self.rx.recv().await
    }
}

impl futures::Stream for EventStream {
    type Item = StreamEvent;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<StreamEvent>> {
        self.rx.poll_recv(cx)
    }
}

impl PersistentPty {
    /// `attach(id, input)`: subscribe with replay from `cursor`. Call [`Attachment::activate`]
    /// after sending the replay to start live events. A controller attachment selects the
    /// terminal for `read`. An observed `exited` event removes the terminal in the background.
    pub async fn attach(&self, id: &str, input: AttachInput) -> Result<Attachment> {
        self.get(id).await?;
        let attachment = self
            .inner
            .daemon
            .subscribe(
                Self::wire_id(id)?,
                &SubscribeInput {
                    cursor: input.cursor,
                    attachment_id: input.attachment_id,
                    role: input.role,
                    takeover: input.takeover,
                },
            )
            .await?;
        let info = Info::from_wire(&attachment.terminal);
        if attachment.role == Role::Controller {
            self.inner
                .current
                .lock()
                .insert(info.session_id.clone(), id.to_string());
        }
        let weak = Arc::downgrade(&self.inner);
        let pty_id = id.to_string();
        let hook: daemon::EventHook = Arc::new(move |event: &StreamEvent| {
            if matches!(event, StreamEvent::Exited { .. }) {
                remove_visible_exit(&weak, &pty_id);
            }
        });
        Ok(Attachment {
            info,
            role: attachment.role,
            generation: attachment.generation,
            replay: attachment.replay.clone(),
            inner: attachment,
            hook,
        })
    }
}

/// `removeVisibleExit`: background, de-duplicated removal of a terminal seen exiting.
fn remove_visible_exit(weak: &Weak<Inner>, id: &str) {
    let Some(inner) = weak.upgrade() else { return };
    if !inner.removing.lock().insert(id.to_string()) {
        return;
    }
    let id = id.to_string();
    tokio::spawn(async move {
        let service = PersistentPty { inner };
        match service.remove(&id).await {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(error) => {
                tracing::warn!(id = %id, error = %error, "failed to remove visible exited terminal");
            }
        }
        service.inner.removing.lock().remove(&id);
    });
}
