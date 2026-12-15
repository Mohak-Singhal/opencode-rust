//! `Bun.write` mutation preview, target writes and file removal
//! (extracted from `bun/file.rs`; used by the sink/value constructors there).

use oc_codemode::host::HostValue;
use oc_tools::file_access::Target;
use oc_tools::{ToolContext, file_access};

use super::super::{RecordChange, io_node_error, node_error, permission_error};

pub(super) fn mutation_preview(
    target: &Target,
    before: Option<&[u8]>,
    after: &[u8],
    diff: bool,
    status: &str,
) -> Option<oc_tools::file_diff::FileDiff> {
    if !diff {
        return None;
    }
    let after = std::str::from_utf8(after).ok()?;
    let before = match before {
        Some(bytes) => std::str::from_utf8(bytes).ok()?,
        None => "",
    };
    Some(oc_tools::file_diff::file_diff(
        &target.resource,
        before,
        after,
        status,
    ))
}

// reason: each parameter is an independent input; a parameter struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_target(
    ctx: &ToolContext,
    target: Target,
    name: &str,
    bytes: &[u8],
    create_path: bool,
    diff: bool,
    append: bool,
    record: &RecordChange,
) -> Result<usize, HostValue> {
    file_access::authorize_external(ctx, &[&target], None)
        .await
        .map_err(permission_error)?;
    let _lock = oc_tools::file_mutation::with_lock(std::slice::from_ref(&target.absolute)).await;
    match tokio::fs::symlink_metadata(&target.absolute).await {
        Ok(meta) if meta.is_dir() => return Err(node_error("EISDIR", "open", name)),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !create_path && let Some(parent) = target.absolute.parent() {
                match tokio::fs::metadata(parent).await {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => return Err(node_error("ENOTDIR", "open", name)),
                    Err(e) => return Err(io_node_error(&e, "open", name)),
                }
            }
        }
        Err(err) => return Err(io_node_error(&err, "open", name)),
    }
    let before = if append {
        if tokio::fs::symlink_metadata(&target.absolute).await.is_ok() {
            Some(Vec::new())
        } else {
            None
        }
    } else {
        match oc_tools::file_mutation::read_bytes(&target.absolute) {
            Ok(bytes) => Some(bytes),
            Err(oc_tools::file_mutation::FileError::NotFound) => None,
            Err(error) => return Err(HostValue::error("Error", error.patch_message())),
        }
    };
    let status = if before.is_none() {
        "added"
    } else {
        "modified"
    };
    let preview = mutation_preview(
        &target,
        if append { None } else { before.as_deref() },
        bytes,
        diff,
        status,
    );
    let metadata = preview.as_ref().map(|preview| {
        let mut metadata = oc_schema::Metadata::new();
        metadata.insert("files".into(), serde_json::json!([preview.to_json()]));
        metadata
    });
    ctx.host
        .ask_permission(ctx.permission(
            "edit",
            vec![target.resource.clone()],
            Some(vec!["*".into()]),
            metadata,
        ))
        .await
        .map_err(permission_error)?;
    if append {
        oc_tools::file_mutation::append(&target.absolute, &target.resource, bytes)
            .await
            .map_err(|e| HostValue::error("Error", e.patch_message()))?;
    } else if create_path {
        oc_tools::file_mutation::write(&target.absolute, &target.resource, bytes)
            .await
            .map_err(|e| HostValue::error("Error", e.patch_message()))?;
    } else {
        tokio::fs::write(&target.absolute, bytes)
            .await
            .map_err(|e| io_node_error(&e, "open", name))?;
    }
    ctx.host
        .files_changed(&ctx.session_id, std::slice::from_ref(&target.absolute))
        .await;
    if append {
        let change = match (status, preview) {
            ("added", Some(p)) => crate::codemode::diffs::Change {
                file: p.file,
                status: p.status,
                additions: Some(p.additions as f64),
                deletions: Some(p.deletions as f64),
                patch: Some(p.patch),
            },
            ("modified", Some(p)) => crate::codemode::diffs::Change {
                file: target.resource.clone(),
                status: "modified".into(),
                additions: Some(p.additions as f64),
                deletions: None,
                patch: None,
            },
            _ => crate::codemode::diffs::Change {
                file: target.resource.clone(),
                status: status.into(),
                additions: None,
                deletions: None,
                patch: None,
            },
        };
        record(change);
    } else if status != "modified"
        || !preview
            .as_ref()
            .is_some_and(|preview| preview.additions == 0 && preview.deletions == 0)
    {
        let change = if let Some(preview) = preview {
            crate::codemode::diffs::Change {
                file: preview.file,
                status: preview.status,
                additions: Some(preview.additions as f64),
                deletions: Some(preview.deletions as f64),
                patch: Some(preview.patch),
            }
        } else {
            crate::codemode::diffs::Change {
                file: target.resource.clone(),
                status: status.into(),
                additions: None,
                deletions: None,
                patch: None,
            }
        };
        record(change);
    }
    Ok(bytes.len())
}

pub(super) async fn remove_file(
    ctx: &ToolContext,
    target: Target,
    name: &str,
    record: &RecordChange,
) -> Result<(), HostValue> {
    file_access::authorize_external(ctx, &[&target], None)
        .await
        .map_err(permission_error)?;
    let _lock = oc_tools::file_mutation::with_lock(std::slice::from_ref(&target.absolute)).await;
    match tokio::fs::symlink_metadata(&target.absolute).await {
        Ok(meta) if meta.is_dir() => return Err(node_error("EISDIR", "unlink", name)),
        Ok(_) => {}
        Err(e) => return Err(io_node_error(&e, "unlink", name)),
    }
    ctx.host
        .ask_permission(ctx.permission(
            "edit",
            vec![target.resource.clone()],
            Some(vec!["*".into()]),
            None,
        ))
        .await
        .map_err(permission_error)?;
    oc_tools::file_mutation::remove(&target.absolute)
        .map_err(|e| HostValue::error("Error", e.patch_message()))?;
    ctx.host
        .files_changed(&ctx.session_id, std::slice::from_ref(&target.absolute))
        .await;
    record(crate::codemode::diffs::Change {
        file: target.resource.clone(),
        status: "deleted".into(),
        additions: None,
        deletions: None,
        patch: None,
    });
    Ok(())
}
