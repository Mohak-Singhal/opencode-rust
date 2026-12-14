//! Filesystem endpoints: list, find and watch/unwatch.

use oc_server::generated::{
    ExperimentalFsUnwatchRequest, ExperimentalFsWatchRequest, FileSystemEntry, FsFindRequest,
    FsFindType, FsListRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::from_json;

impl Engine {
    pub(super) async fn fs_list_inherent(
        &self,
        ctx: &RequestContext,
        req: FsListRequest,
    ) -> Result<Vec<FileSystemEntry>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        crate::fs::blocking_read(move || {
            crate::fs::list(&loc.key, req.path.as_deref())?
                .into_iter()
                .map(from_json)
                .collect()
        })
        .await
    }

    pub(super) async fn fs_find_inherent(
        &self,
        ctx: &RequestContext,
        req: FsFindRequest,
    ) -> Result<Vec<FileSystemEntry>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let kind = req.r#type.map(|t| match t {
            FsFindType::File => "file",
            FsFindType::Directory => "directory",
        });
        let root = std::path::PathBuf::from(&loc.key);
        let vcs = loc.vcs().is_some();
        let query = req.query;
        let limit = req.limit;
        let found =
            crate::fs::blocking_read(move || Ok(crate::fs::find(root, &query, kind, limit, vcs)))
                .await?;
        found.into_iter().map(from_json).collect()
    }

    pub(super) async fn experimental_fs_watch_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsWatchRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Same confinement as read: the file must exist inside the location.
        let read_loc = loc.clone();
        let path = req.body.path.clone();
        crate::fs::blocking_read(move || crate::fs::read(&read_loc, &read_loc.key, &path)).await?;
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        let file = oc_git::paths::resolve(std::path::Path::new(&loc.key), &req.body.path);
        self.file_watch.watch(&location, &file).map_err(|error| {
            ApiError::service_unavailable(error.to_string(), Some("filewatcher".into()))
        })
    }

    pub(super) async fn experimental_fs_unwatch_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsUnwatchRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        self.file_watch.unwatch(
            &location,
            &oc_git::paths::resolve(std::path::Path::new(&loc.key), &req.body.path),
        );
        Ok(())
    }
}
