//! `Bun.file` / `Bun.write` values: file sinks, reads, writes, mutation previews, and removal.

use std::sync::Arc;

use oc_codemode::host::{HostCall, HostValue};
use oc_tools::file_access::Target;
use oc_tools::{ToolContext, file_access};
use parking_lot::Mutex;

use super::{
    RecordChange, async_function, file_bytes, function, io_node_error, mime, node_error,
    permission_error, stat_object, supports,
};

#[derive(Default)]
pub(super) struct FileSinkState {
    pub(super) chunks: Vec<Vec<u8>>,
    pub(super) buffered: usize,
    pub(super) started: bool,
}

pub(super) fn sink_chunk_bytes(value: Option<&HostValue>) -> Result<Vec<u8>, HostValue> {
    match value {
        Some(HostValue::String(s)) => Ok(s.as_bytes().to_vec()),
        Some(HostValue::Bytes(b) | HostValue::Buffer(b)) => Ok(b.clone()),
        _ => Err(HostValue::error(
            "TypeError",
            "A file writer takes a string or a Uint8Array.",
        )),
    }
}

pub(super) fn writer_value(
    ctx: ToolContext,
    record: RecordChange,
    name: String,
    target: Target,
    options: Option<&HostValue>,
) -> Result<HostValue, HostValue> {
    supports("A file writer", options, &["highWaterMark"])?;
    let high_water_mark = match options {
        Some(HostValue::Object(fields)) => fields
            .iter()
            .find(|(k, _)| k == "highWaterMark")
            .and_then(|(_, v)| match v {
                HostValue::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as usize),
                _ => None,
            })
            .unwrap_or(usize::MAX),
        _ => usize::MAX,
    };
    let state = Arc::new(Mutex::new(FileSinkState::default()));
    let flush_lock = Arc::new(tokio::sync::Mutex::new(()));

    let flush_ctx = ctx.clone();
    let flush_record = record.clone();
    let flush_name = name.clone();
    let flush_target = target.clone();
    let flush_state = state.clone();
    let flush_guard = flush_lock.clone();
    let do_flush = move || {
        let ctx = flush_ctx.clone();
        let record = flush_record.clone();
        let name = flush_name.clone();
        let target = flush_target.clone();
        let state = flush_state.clone();
        let guard = flush_guard.clone();
        async move {
            let _flush_guard = guard.lock().await;
            let (buf, started) = {
                let s = state.lock();
                if s.chunks.is_empty() {
                    return Ok(HostValue::Number(0.0));
                }
                let mut buf = Vec::with_capacity(s.buffered);
                for c in &s.chunks {
                    buf.extend_from_slice(c);
                }
                (buf, s.started)
            };
            let written =
                write_target(&ctx, target, &name, &buf, false, true, started, &record).await?;
            {
                let mut s = state.lock();
                s.started = true;
                s.chunks.clear();
                s.buffered = 0;
            }
            Ok(HostValue::Number(written as f64))
        }
    };

    let flush_fn_impl = do_flush.clone();
    let flush_fn = async_function("FileSink.flush", 0, move |_| {
        let f = flush_fn_impl();
        Box::pin(f)
    });
    let end_fn_impl = do_flush.clone();
    let end_fn = async_function("FileSink.end", 0, move |_| {
        let f = end_fn_impl();
        Box::pin(f)
    });

    let write_state = state;
    let write_flush = do_flush;
    let write_fn = function("FileSink.write", 1, move |args| {
        let bytes = match sink_chunk_bytes(args.first()) {
            Ok(b) => b,
            Err(e) => return HostCall::Ready(Err(e)),
        };
        let len = bytes.len();
        let should_flush = {
            let mut s = write_state.lock();
            s.buffered = s.buffered.saturating_add(len);
            s.chunks.push(bytes);
            s.buffered >= high_water_mark
        };
        if !should_flush {
            HostCall::Ready(Ok(HostValue::Number(len as f64)))
        } else {
            let fut = write_flush();
            HostCall::Pending(Box::pin(async move {
                fut.await?;
                Ok(HostValue::Number(len as f64))
            }))
        }
    });

    Ok(HostValue::Object(vec![
        ("write".into(), write_fn),
        ("flush".into(), flush_fn),
        ("end".into(), end_fn),
    ]))
}

// reason: each parameter is an independent input; a parameter struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub(super) fn file_value(
    ctx: ToolContext,
    record: RecordChange,
    name: String,
    target: Target,
    requested_type: Option<&HostValue>,
    size: u64,
    last_modified: f64,
    range: Option<(usize, usize)>,
) -> HostValue {
    let content_type = mime(&name, requested_type);
    let bytes = bytes_fn(target.clone(), name.clone(), range);
    let text = text_fn(bytes.clone());
    let json = json_fn(bytes.clone());
    let read_target = target.clone();
    let exists = async_function("BunFile.exists", 0, move |_| {
        let path = read_target.absolute.clone();
        Box::pin(async move {
            Ok(HostValue::Bool(
                tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file()),
            ))
        })
    });
    let stat_target = target.clone();
    let stat_name = name.clone();
    let stat = async_function("BunFile.stat", 0, move |_| {
        let target = stat_target.clone();
        let name = stat_name.clone();
        Box::pin(async move { stat_object(target, &name) })
    });
    let write = write_fn(&ctx, &record, &name, &target);
    let unlink = unlink_fn(&ctx, &record, &name, &target);
    let slice = slice_fn(
        &ctx,
        &record,
        &name,
        &target,
        content_type.clone(),
        size,
        last_modified,
    );
    let writer_ctx = ctx;
    let writer_record = record;
    let writer_name = name.clone();
    let writer_target = target;
    let writer = function("BunFile.writer", 1, move |args| {
        HostCall::Ready(writer_value(
            writer_ctx.clone(),
            writer_record.clone(),
            writer_name.clone(),
            writer_target.clone(),
            args.first(),
        ))
    });
    HostValue::Object(vec![
        ("name".into(), HostValue::String(name)),
        ("type".into(), HostValue::String(content_type)),
        ("size".into(), HostValue::Number(size as f64)),
        ("lastModified".into(), HostValue::Number(last_modified)),
        ("text".into(), text),
        ("json".into(), json),
        ("bytes".into(), bytes.clone()),
        ("arrayBuffer".into(), bytes),
        ("exists".into(), exists),
        ("stat".into(), stat),
        ("slice".into(), slice),
        ("write".into(), write),
        ("delete".into(), unlink.clone()),
        ("unlink".into(), unlink),
        ("writer".into(), writer),
    ])
}

/// `BunFile.bytes` (also `arrayBuffer`).
fn bytes_fn(target: Target, name: String, range: Option<(usize, usize)>) -> HostValue {
    async_function("BunFile.bytes", 0, move |_| {
        let target = target.clone();
        let name = name.clone();
        Box::pin(async move { file_bytes(&target, &name, range).map(HostValue::Bytes) })
    })
}

/// `BunFile.text`, decoded from `bytes`.
fn text_fn(bytes: HostValue) -> HostValue {
    async_function("BunFile.text", 0, move |_| {
        let bytes = bytes.clone();
        Box::pin(async move {
            call_value(bytes, vec![]).await.map(|v| match v {
                HostValue::Bytes(b) => HostValue::String(decode_text(&b)),
                _ => HostValue::String(String::new()),
            })
        })
    })
}

/// `BunFile.json`, parsed from `bytes`.
fn json_fn(bytes: HostValue) -> HostValue {
    async_function("BunFile.json", 0, move |_| {
        let bytes = bytes.clone();
        Box::pin(async move {
            let bytes = call_value(bytes, vec![]).await?;
            let HostValue::Bytes(bytes) = bytes else {
                return Err(HostValue::error(
                    "SyntaxError",
                    "Unexpected end of JSON input",
                ));
            };
            serde_json::from_str(&decode_text(&bytes))
                .map(host_json)
                .map_err(|e| HostValue::error("SyntaxError", e.to_string()))
        })
    })
}

/// `BunFile.write`.
fn write_fn(ctx: &ToolContext, record: &RecordChange, name: &str, target: &Target) -> HostValue {
    let (write_ctx, write_record, write_name, destination_target) = (
        ctx.clone(),
        record.clone(),
        name.to_string(),
        target.clone(),
    );
    async_function("BunFile.write", 1, move |args| {
        let ctx = write_ctx.clone();
        let target = destination_target.clone();
        let name = write_name.clone();
        let record = write_record.clone();
        Box::pin(async move {
            let create_path = match args.get(1) {
                Some(HostValue::Bool(b)) => *b,
                _ => true,
            };
            let (bytes, diff) = data_bytes(args.first()).await?;
            write_target(
                &ctx,
                target,
                &name,
                &bytes,
                create_path,
                diff,
                false,
                &record,
            )
            .await
            .map(|n| HostValue::Number(n as f64))
        })
    })
}

/// `BunFile.unlink` (also `delete`).
fn unlink_fn(ctx: &ToolContext, record: &RecordChange, name: &str, target: &Target) -> HostValue {
    let (remove_ctx, remove_target, remove_name, remove_record) = (
        ctx.clone(),
        target.clone(),
        name.to_string(),
        record.clone(),
    );
    async_function("BunFile.unlink", 0, move |_| {
        let ctx = remove_ctx.clone();
        let target = remove_target.clone();
        let name = remove_name.clone();
        let record = remove_record.clone();
        Box::pin(async move {
            remove_file(&ctx, target, &name, &record)
                .await
                .map(|_| HostValue::Undefined)
        })
    })
}

/// `BunFile.slice`: a new file value over a byte range of the same file.
fn slice_fn(
    ctx: &ToolContext,
    record: &RecordChange,
    name: &str,
    target: &Target,
    slice_type: String,
    original_size: u64,
    last_modified: f64,
) -> HostValue {
    let (slice_ctx, slice_record, slice_name, slice_target) = (
        ctx.clone(),
        record.clone(),
        name.to_string(),
        target.clone(),
    );
    function("BunFile.slice", 2, move |args| {
        let at = |i: usize| match args.get(i) {
            Some(HostValue::Number(n)) if n.is_finite() => *n as i64,
            _ => {
                if i == 0 {
                    0
                } else {
                    original_size as i64
                }
            }
        };
        let raw_start = at(0);
        let raw_end = at(1);
        let start = if raw_start < 0 {
            (original_size as i64 + raw_start).max(0) as usize
        } else {
            (raw_start as usize).min(original_size as usize)
        };
        let end = if raw_end < 0 {
            (original_size as i64 + raw_end).max(0) as usize
        } else {
            (raw_end as usize).min(original_size as usize)
        };
        let length = end.saturating_sub(start);
        let typ = args
            .iter()
            .find_map(|v| {
                if let HostValue::String(s) = v {
                    Some(HostValue::String(s.clone()))
                } else {
                    None
                }
            })
            .unwrap_or(HostValue::String(slice_type.clone()));
        HostCall::Ready(Ok(file_value(
            slice_ctx.clone(),
            slice_record.clone(),
            slice_name.clone(),
            slice_target.clone(),
            Some(&typ),
            length as u64,
            last_modified,
            Some((start, length)),
        )))
    })
}

pub(super) fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

pub(super) fn host_json(value: serde_json::Value) -> HostValue {
    match value {
        serde_json::Value::Null => HostValue::Null,
        serde_json::Value::Bool(v) => HostValue::Bool(v),
        serde_json::Value::Number(v) => HostValue::Number(v.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(v) => HostValue::String(v),
        serde_json::Value::Array(values) => {
            HostValue::Array(values.into_iter().map(host_json).collect())
        }
        serde_json::Value::Object(fields) => {
            HostValue::Object(fields.into_iter().map(|(k, v)| (k, host_json(v))).collect())
        }
    }
}

pub(super) async fn call_value(
    value: HostValue,
    args: Vec<HostValue>,
) -> Result<HostValue, HostValue> {
    let HostValue::Function(function) = value else {
        return Err(HostValue::error("TypeError", "Expected a file method."));
    };
    match function.call(args) {
        HostCall::Ready(value) => value,
        HostCall::Pending(future) | HostCall::Block(future) => future.await,
    }
}

pub(super) fn to_bytes(value: &HostValue) -> Option<Vec<u8>> {
    match value {
        HostValue::String(s) => Some(s.as_bytes().to_vec()),
        HostValue::Bytes(b) | HostValue::Buffer(b) => Some(b.clone()),
        HostValue::Number(n) => Some(n.to_string().into_bytes()),
        HostValue::Bool(b) => Some(b.to_string().into_bytes()),
        _ => None,
    }
}

pub(super) fn unwritable() -> HostValue {
    HostValue::error(
        "TypeError",
        "Bun.write expects a string, a Uint8Array, a BunFile, or a Response as the data to write.",
    )
}

pub(super) async fn data_bytes(value: Option<&HostValue>) -> Result<(Vec<u8>, bool), HostValue> {
    let Some(value) = value else {
        return Err(unwritable());
    };
    if let Some(bytes) = to_bytes(value) {
        return Ok((bytes, true));
    }
    if let HostValue::Object(fields) = value {
        let method = ["bytes", "arrayBuffer", "text"]
            .into_iter()
            .find_map(|name| {
                fields
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
                    .filter(|v| matches!(v, HostValue::Function(_)))
            })
            .ok_or_else(unwritable)?;
        let copied_file = matches!(&method, HostValue::Function(f) if f.name() == "BunFile.bytes");
        let result = call_value(method, vec![]).await?;
        if let Some(bytes) = to_bytes(&result) {
            return Ok((bytes, !copied_file));
        }
    }
    Err(unwritable())
}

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
pub(super) async fn write_target(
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
