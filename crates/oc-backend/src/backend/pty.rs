//! PTY endpoints: list, create, update, remove and the websocket attach.

use std::sync::Arc;

use futures::StreamExt;
use oc_server::generated::{
    Pty, PtyCreateRequest, PtyListRequest, PtyRemoveRequest, PtyUpdateRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

use super::helpers::{PtyHandle, pty_error};

impl Engine {
    pub(super) async fn pty_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: PtyListRequest,
    ) -> Result<Vec<Pty>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let owned = self.pty_owner.lock().clone();
        self.app
            .ptys
            .list()
            .into_iter()
            .filter(|p| owned.get(&p.id) == Some(&loc.key))
            .map(conv)
            .collect()
    }

    pub(super) async fn pty_create_inherent(
        &self,
        ctx: &RequestContext,
        req: PtyCreateRequest,
    ) -> Result<Pty, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let b = req.body;
        // `{...body.env, ...PtyEnvironment.get()}` — the PTY environment contributes nothing locally.
        let input = oc_core::pty::CreateInput {
            command: b.command,
            args: b.args,
            cwd: b.cwd.filter(|c| !c.is_empty()),
            title: b.title,
            env: b.env.map(|e| e.into_iter().collect()),
        };
        let shell = oc_tools::shell::select::resolve(
            oc_tools::shell::select::Priority::Config,
            oc_config::fold::shell(&loc.location.entries),
            Some(&self.app.global.bin),
        );
        let info = self
            .app
            .ptys
            .create(input, &loc.key, &ctx.location.directory, &shell)
            .map_err(|e| ApiError::defect(e.to_string()))?;
        self.pty_owner
            .lock()
            .insert(info.id.clone(), loc.key.clone());
        conv(info)
    }

    pub(super) async fn pty_update_inherent(
        &self,
        ctx: &RequestContext,
        req: PtyUpdateRequest,
    ) -> Result<Pty, ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        let size = req.body.size.map(|s| {
            (
                s.rows.clamp(1, u16::MAX as i64) as u16,
                s.cols.clamp(1, u16::MAX as i64) as u16,
            )
        });
        conv(
            self.app
                .ptys
                .update(&req.pty_id, req.body.title, size)
                .map_err(pty_error)?,
        )
    }

    pub(super) async fn pty_remove_inherent(
        &self,
        ctx: &RequestContext,
        req: PtyRemoveRequest,
    ) -> Result<(), ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        self.app.ptys.remove(&req.pty_id).map_err(pty_error)?;
        self.pty_owner.lock().remove(&req.pty_id);
        Ok(())
    }

    pub(super) async fn pty_connect_inherent(
        &self,
        ctx: &RequestContext,
        req: oc_server::PtyAttachRequest,
    ) -> Result<oc_server::PtyAttachment, ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        let mut attachment =
            self.app
                .ptys
                .attach(&req.pty_id, req.cursor)
                .map_err(|e| match e {
                    oc_core::pty::PtyError::Exited(_) => ApiError::pty_exited(),
                    other => pty_error(other),
                })?;
        let rx = std::mem::replace(&mut attachment.rx, tokio::sync::mpsc::unbounded_channel().1);
        let replay = std::mem::take(&mut attachment.replay);
        let cursor = attachment.cursor as i64;
        let attachment = Arc::new(attachment);
        let live = attachment.clone();
        // Chunks queue until the socket has sent the replay; the first poll goes live.
        let output = futures::stream::unfold((rx, Some(live)), |(mut rx, activate)| async move {
            if let Some(a) = &activate {
                a.activate();
            }
            match rx.recv().await {
                Some(oc_core::pty::Chunk::Data(d)) => Some((d, (rx, None))),
                Some(oc_core::pty::Chunk::End(_)) | None => None,
            }
        })
        .boxed();
        // `holdLocation`: the socket closes with 1012 when the PTY's location shuts down.
        let owner = self
            .pty_owner
            .lock()
            .get(&req.pty_id)
            .cloned()
            .unwrap_or_default();
        let mut events = self.app.bus.subscribe();
        let shutdown = futures::FutureExt::boxed(async move {
            loop {
                match events.recv().await {
                    Ok(e)
                        if e.kind == "location.shutdown"
                            && e.location.as_ref().is_some_and(|l| l.directory == owner) =>
                    {
                        return;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => futures::future::pending::<()>().await,
                }
            }
        });
        Ok(oc_server::PtyAttachment {
            replay,
            cursor,
            output,
            control: Arc::new(PtyHandle(attachment)),
            shutdown: Some(shutdown),
        })
    }
}
