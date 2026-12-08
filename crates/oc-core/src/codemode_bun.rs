//! Filesystem-backed subset of upstream `core/codemode/bun.ts` for full Code Mode.

use std::{fs, path::Path, sync::Arc, time::UNIX_EPOCH};

use futures::future::BoxFuture;
use oc_codemode::host::{Extension, GlobalsExtension, HostCall, HostFn, HostValue};
use oc_tools::{
    ToolContext,
    file_access::{self, Kind, Target},
};
use parking_lot::Mutex;

type RecordChange = Arc<dyn Fn(crate::codemode_diffs::Change) + Send + Sync>;

fn error(message: impl Into<String>) -> HostValue {
    HostValue::error("Error", message)
}

fn node_error(code: &str, syscall: &str, path: &str) -> HostValue {
    let (msg, errno) = match code {
        "ENOENT" => ("no such file or directory", -2.0),
        "EISDIR" => ("illegal operation on a directory", -21.0),
        "ENOTDIR" => ("not a directory", -20.0),
        _ => ("unknown error", -1.0),
    };
    HostValue::Error {
        name: "Error".into(),
        message: format!("{code}: {msg}, {syscall} '{path}'"),
        cause: None,
        fields: vec![
            ("code".into(), HostValue::String(code.into())),
            ("errno".into(), HostValue::Number(errno)),
            ("syscall".into(), HostValue::String(syscall.into())),
            ("path".into(), HostValue::String(path.into())),
        ],
    }
}

fn io_node_error(err: &std::io::Error, syscall: &str, path: &str) -> HostValue {
    match err.kind() {
        std::io::ErrorKind::NotFound => node_error("ENOENT", syscall, path),
        std::io::ErrorKind::IsADirectory => node_error("EISDIR", syscall, path),
        std::io::ErrorKind::NotADirectory => node_error("ENOTDIR", syscall, path),
        _ => match err.raw_os_error() {
            Some(21) => node_error("EISDIR", syscall, path),
            Some(20) => node_error("ENOTDIR", syscall, path),
            Some(2) => node_error("ENOENT", syscall, path),
            _ => error(format!("{path}: {err}")),
        },
    }
}

fn permission_error(error: oc_tools::host::PermissionError) -> HostValue {
    HostValue::error("Error", error.into_tool_error("").model_message())
}

fn supports(api: &str, options: Option<&HostValue>, supported: &[&str]) -> Result<(), HostValue> {
    let Some(HostValue::Object(fields)) = options else {
        return Ok(());
    };
    for (key, _) in fields {
        if !supported.contains(&key.as_str()) {
            return Err(HostValue::error(
                "TypeError",
                format!(
                    "{api} does not support the \"{key}\" option in Code Mode. Supported options: {}.",
                    supported.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn path_arg(value: Option<&HostValue>) -> Result<String, HostValue> {
    match value {
        Some(HostValue::String(value)) => {
            if value.starts_with("file:") {
                let url = url::Url::parse(value)
                    .map_err(|_| HostValue::error("TypeError", "Invalid file URL"))?;
                Ok(url
                    .to_file_path()
                    .map_err(|_| HostValue::error("TypeError", "Invalid file URL"))?
                    .to_string_lossy()
                    .into_owned())
            } else {
                Ok(value.clone())
            }
        }
        Some(HostValue::Url(value)) => {
            let url = url::Url::parse(value)
                .map_err(|_| HostValue::error("TypeError", "Invalid file URL"))?;
            Ok(url
                .to_file_path()
                .map_err(|_| HostValue::error("TypeError", "Invalid file URL"))?
                .to_string_lossy()
                .into_owned())
        }
        _ => Err(HostValue::error(
            "TypeError",
            "Bun.file expects a path or file URL.",
        )),
    }
}

fn mime(name: &str, requested: Option<&HostValue>) -> String {
    if let Some(HostValue::String(value)) = requested {
        return value.clone();
    }
    match Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "txt" | "log" | "ini" => "text/plain;charset=utf-8",
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => {
            "text/javascript;charset=utf-8"
        }
        "json" | "map" => "application/json;charset=utf-8",
        "html" | "htm" => "text/html;charset=utf-8",
        "css" => "text/css;charset=utf-8",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "yaml" | "yml" => "text/yaml",
        "toml" => "application/toml",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "wav" => "audio/x-wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn file_bytes(
    target: &Target,
    name: &str,
    range: Option<(usize, usize)>,
) -> Result<Vec<u8>, HostValue> {
    if let Ok(meta) = fs::metadata(&target.absolute)
        && meta.is_dir()
    {
        return Err(node_error("EISDIR", "open", name));
    }
    let bytes = fs::read(&target.absolute).map_err(|e| io_node_error(&e, "open", name))?;
    Ok(match range {
        Some((offset, length)) => bytes
            .get(offset..offset.saturating_add(length).min(bytes.len()))
            .unwrap_or_default()
            .to_vec(),
        None => bytes,
    })
}

fn metadata(path: &Path) -> (u64, f64) {
    match fs::metadata(path) {
        Ok(meta) => {
            let size = if meta.is_dir() {
                fs::symlink_metadata(path)
                    .map(|m| m.len())
                    .unwrap_or(meta.len())
            } else {
                meta.len()
            };
            (
                size,
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs_f64() * 1000.0).trunc())
                    .unwrap_or(0.0),
            )
        }
        Err(_) => (0, 4_503_599_627_370_495.0),
    }
}

fn function(
    name: &str,
    length: usize,
    call: impl Fn(Vec<HostValue>) -> HostCall + Send + Sync + 'static,
) -> HostValue {
    HostFn::new(name, length, call).into_value()
}

fn async_function(
    name: &str,
    length: usize,
    call: impl Fn(Vec<HostValue>) -> BoxFuture<'static, Result<HostValue, HostValue>>
    + Send
    + Sync
    + 'static,
) -> HostValue {
    HostFn::new(name, length, move |args| HostCall::Pending(call(args)))
        .asynchronous()
        .into_value()
}

fn stat_object(target: Target, name: &str) -> Result<HostValue, HostValue> {
    let meta = fs::metadata(&target.absolute).map_err(|e| io_node_error(&e, "stat", name))?;
    let sym = fs::symlink_metadata(&target.absolute).ok();
    let is_symlink = sym.as_ref().is_some_and(|m| m.file_type().is_symlink());
    let is_file = !is_symlink && meta.is_file() || (is_symlink && meta.is_file());
    let is_dir = meta.is_dir();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let size = if is_symlink && is_dir {
        sym.map(|m| m.len()).unwrap_or(meta.len())
    } else {
        meta.len()
    };
    Ok(HostValue::Object(vec![
        ("size".into(), HostValue::Number(size as f64)),
        ("mtimeMs".into(), HostValue::Number(mtime_ms)),
        ("mtime".into(), HostValue::Date(mtime_ms)),
        (
            "isFile".into(),
            function("isFile", 0, move |_| {
                HostCall::Ready(Ok(HostValue::Bool(is_file)))
            }),
        ),
        (
            "isDirectory".into(),
            function("isDirectory", 0, move |_| {
                HostCall::Ready(Ok(HostValue::Bool(is_dir)))
            }),
        ),
        (
            "isSymbolicLink".into(),
            function("isSymbolicLink", 0, move |_| {
                HostCall::Ready(Ok(HostValue::Bool(is_symlink)))
            }),
        ),
    ]))
}

#[derive(Default)]
struct FileSinkState {
    chunks: Vec<Vec<u8>>,
    buffered: usize,
    started: bool,
}

fn sink_chunk_bytes(value: Option<&HostValue>) -> Result<Vec<u8>, HostValue> {
    match value {
        Some(HostValue::String(s)) => Ok(s.as_bytes().to_vec()),
        Some(HostValue::Bytes(b) | HostValue::Buffer(b)) => Ok(b.clone()),
        _ => Err(HostValue::error(
            "TypeError",
            "A file writer takes a string or a Uint8Array.",
        )),
    }
}

fn writer_value(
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

#[allow(clippy::too_many_arguments)]
fn file_value(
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
    let read_target = target.clone();
    let read_name = name.clone();
    let bytes = async_function("BunFile.bytes", 0, move |_| {
        let target = read_target.clone();
        let name = read_name.clone();
        Box::pin(async move { file_bytes(&target, &name, range).map(HostValue::Bytes) })
    });
    let bytes_for_text = bytes.clone();
    let text = async_function("BunFile.text", 0, move |_| {
        let bytes = bytes_for_text.clone();
        Box::pin(async move {
            call_value(bytes, vec![]).await.map(|v| match v {
                HostValue::Bytes(b) => HostValue::String(decode_text(&b)),
                _ => HostValue::String(String::new()),
            })
        })
    });
    let bytes_for_json = bytes.clone();
    let json = async_function("BunFile.json", 0, move |_| {
        let bytes = bytes_for_json.clone();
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
    });
    let read_target = target.clone();
    let exists = async_function("BunFile.exists", 0, move |_| {
        let path = read_target.absolute.clone();
        Box::pin(async move {
            Ok(HostValue::Bool(
                fs::metadata(path).is_ok_and(|m| m.is_file()),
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
    let write_ctx = ctx.clone();
    let write_record = record.clone();
    let write_name = name.clone();
    let destination_target = target.clone();
    let write = async_function("BunFile.write", 1, move |args| {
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
    });
    let remove_ctx = ctx.clone();
    let remove_target = target.clone();
    let remove_name = name.clone();
    let remove_record = record.clone();
    let unlink = async_function("BunFile.unlink", 0, move |_| {
        let ctx = remove_ctx.clone();
        let target = remove_target.clone();
        let name = remove_name.clone();
        let record = remove_record.clone();
        Box::pin(async move {
            remove_file(&ctx, target, &name, &record)
                .await
                .map(|_| HostValue::Undefined)
        })
    });
    let slice_ctx = ctx.clone();
    let slice_record = record.clone();
    let slice_name = name.clone();
    let slice_target = target.clone();
    let slice_type = content_type.clone();
    let original_size = size;
    let slice = function("BunFile.slice", 2, move |args| {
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
    });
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

fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn host_json(value: serde_json::Value) -> HostValue {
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

async fn call_value(value: HostValue, args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    let HostValue::Function(function) = value else {
        return Err(HostValue::error("TypeError", "Expected a file method."));
    };
    match function.call(args) {
        HostCall::Ready(value) => value,
        HostCall::Pending(future) | HostCall::Block(future) => future.await,
    }
}

fn to_bytes(value: &HostValue) -> Option<Vec<u8>> {
    match value {
        HostValue::String(s) => Some(s.as_bytes().to_vec()),
        HostValue::Bytes(b) | HostValue::Buffer(b) => Some(b.clone()),
        HostValue::Number(n) => Some(n.to_string().into_bytes()),
        HostValue::Bool(b) => Some(b.to_string().into_bytes()),
        _ => None,
    }
}

fn unwritable() -> HostValue {
    HostValue::error(
        "TypeError",
        "Bun.write expects a string, a Uint8Array, a BunFile, or a Response as the data to write.",
    )
}

async fn data_bytes(value: Option<&HostValue>) -> Result<(Vec<u8>, bool), HostValue> {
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

fn mutation_preview(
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

#[allow(clippy::too_many_arguments)]
async fn write_target(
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
    match fs::symlink_metadata(&target.absolute) {
        Ok(meta) if meta.is_dir() => return Err(node_error("EISDIR", "open", name)),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !create_path && let Some(parent) = target.absolute.parent() {
                match fs::metadata(parent) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => return Err(node_error("ENOTDIR", "open", name)),
                    Err(e) => return Err(io_node_error(&e, "open", name)),
                }
            }
        }
        Err(err) => return Err(io_node_error(&err, "open", name)),
    }
    let before = if append {
        if fs::symlink_metadata(&target.absolute).is_ok() {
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
        fs::write(&target.absolute, bytes).map_err(|e| io_node_error(&e, "open", name))?;
    }
    ctx.host
        .files_changed(&ctx.session_id, std::slice::from_ref(&target.absolute))
        .await;
    if append {
        let change = match (status, preview) {
            ("added", Some(p)) => crate::codemode_diffs::Change {
                file: p.file,
                status: p.status,
                additions: Some(p.additions as f64),
                deletions: Some(p.deletions as f64),
                patch: Some(p.patch),
            },
            ("modified", Some(p)) => crate::codemode_diffs::Change {
                file: target.resource.clone(),
                status: "modified".into(),
                additions: Some(p.additions as f64),
                deletions: None,
                patch: None,
            },
            _ => crate::codemode_diffs::Change {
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
            crate::codemode_diffs::Change {
                file: preview.file,
                status: preview.status,
                additions: Some(preview.additions as f64),
                deletions: Some(preview.deletions as f64),
                patch: Some(preview.patch),
            }
        } else {
            crate::codemode_diffs::Change {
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

async fn remove_file(
    ctx: &ToolContext,
    target: Target,
    name: &str,
    record: &RecordChange,
) -> Result<(), HostValue> {
    file_access::authorize_external(ctx, &[&target], None)
        .await
        .map_err(permission_error)?;
    let _lock = oc_tools::file_mutation::with_lock(std::slice::from_ref(&target.absolute)).await;
    match fs::symlink_metadata(&target.absolute) {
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
    record(crate::codemode_diffs::Change {
        file: target.resource.clone(),
        status: "deleted".into(),
        additions: None,
        deletions: None,
        patch: None,
    });
    Ok(())
}

fn glob_value(ctx: ToolContext, pattern: String) -> HostValue {
    let for_match = pattern.clone();
    let scan_ctx = ctx.clone();
    let scan_pattern = pattern.clone();
    let scan = async_function("Bun.Glob.scan", 1, move |args| {
        let ctx = scan_ctx.clone();
        let pattern = scan_pattern.clone();
        Box::pin(async move { scan_glob(&ctx, &pattern, args.first()).await })
    });
    let scan_ctx = ctx;
    let scan_pattern = pattern;
    let scan_sync = HostFn::new("Bun.Glob.scanSync", 1, move |args| {
        let ctx = scan_ctx.clone();
        let pattern = scan_pattern.clone();
        HostCall::Block(Box::pin(async move {
            scan_glob(&ctx, &pattern, args.first()).await
        }))
    })
    .into_value();
    HostValue::Object(vec![
        ("scan".into(), scan),
        ("scanSync".into(), scan_sync),
        (
            "match".into(),
            function("Bun.Glob.match", 1, move |args| {
                let name = match args.first() {
                    Some(HostValue::String(s)) => s,
                    _ => {
                        return HostCall::Ready(Err(HostValue::error(
                            "TypeError",
                            "Bun.Glob.match expects a string.",
                        )));
                    }
                };
                HostCall::Ready(Ok(HostValue::Bool(oc_codemode::glob::matches(
                    &for_match, name,
                ))))
            }),
        ),
    ])
}

fn has_glob_magic(segment: &str) -> bool {
    segment.chars().any(|c| {
        matches!(
            c,
            '*' | '?' | '[' | ']' | '{' | '}' | '(' | ')' | '!' | '+' | '@'
        )
    })
}

fn names_hidden(segment: &str) -> bool {
    segment.starts_with('.')
        || segment.contains("{.")
        || segment.contains("(.")
        || segment.contains(",.")
        || segment.contains("|.")
}

async fn scan_glob(
    ctx: &ToolContext,
    given: &str,
    input: Option<&HostValue>,
) -> Result<HostValue, HostValue> {
    if let Some(HostValue::Object(_)) = input {
        supports(
            "A Bun.Glob scan",
            input,
            &["cwd", "dot", "absolute", "onlyFiles"],
        )?;
    }
    let mut cwd = ".".to_string();
    let mut dot = false;
    let mut absolute = false;
    let mut only_files = true;
    match input {
        Some(HostValue::String(s)) => cwd = s.clone(),
        Some(HostValue::Object(options)) => {
            for (key, value) in options {
                match (key.as_str(), value) {
                    ("cwd", HostValue::String(v)) => cwd = v.clone(),
                    ("dot", HostValue::Bool(v)) => dot = *v,
                    ("absolute", HostValue::Bool(v)) => absolute = *v,
                    ("onlyFiles", HostValue::Bool(v)) => only_files = *v,
                    ("cwd" | "dot" | "absolute" | "onlyFiles", HostValue::Undefined) => {}
                    (name, _) => {
                        return Err(HostValue::error(
                            "TypeError",
                            format!("Invalid value for Bun.Glob.scan option: {name}"),
                        ));
                    }
                }
            }
        }
        Some(HostValue::Undefined) | None => {}
        _ => {
            return Err(HostValue::error(
                "TypeError",
                "Bun.Glob.scan expects a cwd string or options object.",
            ));
        }
    }

    let mut pattern = given;
    while let Some(rest) = pattern.strip_prefix("./") {
        pattern = rest;
    }
    let is_abs_pattern = Path::new(pattern).is_absolute();
    let segments: Vec<&str> = pattern.split('/').collect();
    let wild = segments.iter().position(|s| has_glob_magic(s));
    let fixed = match wild {
        Some(idx) => {
            let joined = segments[..idx].join("/");
            if joined.is_empty() {
                if is_abs_pattern { "/" } else { "." }.to_string()
            } else {
                joined
            }
        }
        None => {
            if pattern.is_empty() {
                ".".to_string()
            } else {
                pattern.to_string()
            }
        }
    };
    let base = if is_abs_pattern {
        fixed.clone()
    } else if fixed == "." {
        cwd.clone()
    } else {
        Path::new(&cwd).join(&fixed).to_string_lossy().into_owned()
    };

    let target = file_access::resolve(ctx, &base, Some(Kind::Directory));
    file_access::authorize_external(ctx, &[&target], None)
        .await
        .map_err(permission_error)?;
    ctx.host
        .ask_permission(ctx.permission(
            "read",
            vec![target.resource.clone()],
            Some(vec!["*".into()]),
            None,
        ))
        .await
        .map_err(permission_error)?;

    if wild.is_none() {
        let mut results = Vec::new();
        if let Ok(meta) = fs::symlink_metadata(&target.absolute)
            && (!only_files || meta.is_file())
        {
            if absolute {
                let cwd_target = file_access::resolve(ctx, &cwd, Some(Kind::Directory));
                results.push(
                    cwd_target
                        .absolute
                        .join(pattern)
                        .to_string_lossy()
                        .into_owned(),
                );
            } else {
                results.push(pattern.to_string());
            }
        }
        return Ok(HostValue::Array(
            results.into_iter().map(HostValue::String).collect(),
        ));
    }

    let wild_idx = wild.unwrap();
    let max_depth = if pattern.contains("**") {
        usize::MAX
    } else {
        segments.len().saturating_sub(wild_idx)
    };
    let hidden = dot || segments[wild_idx..].iter().any(|s| names_hidden(s));

    let prefix_display = if is_abs_pattern {
        fixed.clone()
    } else if fixed == "." {
        String::new()
    } else {
        fixed.clone()
    };
    let cwd_target = if absolute {
        Some(file_access::resolve(ctx, &cwd, Some(Kind::Directory)))
    } else {
        None
    };

    let mut out = Vec::new();
    match fs::read_dir(&target.absolute) {
        Ok(_) => {
            walk_glob(
                &target.absolute,
                Path::new(""),
                max_depth,
                hidden,
                &mut |rel, kind| {
                    let is_file = kind.is_file();
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    let candidate = if prefix_display.is_empty() {
                        rel_s
                    } else if prefix_display == "/" {
                        format!("/{rel_s}")
                    } else {
                        format!("{prefix_display}/{rel_s}")
                    };
                    if (!only_files || is_file) && glob_matches_with_dot(pattern, &candidate, dot) {
                        let rendered = if let Some(cwd_t) = &cwd_target {
                            if is_abs_pattern {
                                candidate
                            } else {
                                cwd_t
                                    .absolute
                                    .join(&candidate)
                                    .to_string_lossy()
                                    .into_owned()
                            }
                        } else {
                            candidate
                        };
                        out.push(rendered);
                        if out.len() >= 20_000 {
                            return Err(error("Bun.Glob result limit exceeded"));
                        }
                    }
                    Ok(())
                },
            )?;
        }
        Err(e) if wild_idx > 0 => {
            // Fixed path prefix that does not exist / isn't a directory matches nothing.
            let _ = e;
        }
        Err(e) => {
            return Err(io_node_error(&e, "scandir", &cwd));
        }
    }
    Ok(HostValue::Array(
        out.into_iter().map(HostValue::String).collect(),
    ))
}

fn glob_matches_with_dot(pattern: &str, path: &str, dot: bool) -> bool {
    if !oc_codemode::glob::matches(pattern, path) {
        return false;
    }
    if dot {
        return true;
    }
    // Check dot segments unless the pattern explicitly matches them.
    let p_segs: Vec<&str> = path.split('/').collect();
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    for (idx, seg) in p_segs.iter().enumerate() {
        if seg.starts_with('.') {
            let explicit = pat_segs.get(idx).is_some_and(|ps| names_hidden(ps))
                || pat_segs
                    .iter()
                    .any(|ps| names_hidden(ps) && pattern.contains("**"));
            if !explicit {
                return false;
            }
        }
    }
    true
}

fn walk_glob(
    root: &Path,
    relative: &Path,
    depth: usize,
    hidden: bool,
    visit: &mut impl FnMut(&Path, fs::FileType) -> Result<(), HostValue>,
) -> Result<(), HostValue> {
    if depth == 0 {
        return Ok(());
    }
    let dir = root.join(relative);
    let entries =
        fs::read_dir(&dir).map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if !hidden && name_s.starts_with('.') {
            continue;
        }
        let rel = relative.join(name_s.as_ref());
        let kind = entry
            .file_type()
            .map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
        visit(&rel, kind)?;
        // Follow real directories only (not symlinks), stopping when depth reaches 1.
        if depth > 1 && kind.is_dir() {
            walk_glob(root, &rel, depth - 1, hidden, visit)?;
        }
    }
    Ok(())
}

/// The filesystem service extension is installed only for full Code Mode executions.
pub(crate) fn extension(ctx: ToolContext, record: RecordChange) -> Arc<dyn Extension> {
    let file_ctx = ctx.clone();
    let file_record = record.clone();
    let file = HostFn::new("Bun.file", 1, move |args| {
        if let Err(err) = supports("Bun.file", args.get(1), &["type"]) {
            return HostCall::Ready(Err(err));
        }
        let ctx = file_ctx.clone();
        let record = file_record.clone();
        let name = match path_arg(args.first()) {
            Ok(name) => name,
            Err(error) => return HostCall::Ready(Err(error)),
        };
        let requested_type = match args.get(1) {
            Some(HostValue::Object(opts)) => opts
                .iter()
                .find(|(k, _)| k == "type")
                .map(|(_, v)| v.clone()),
            _ => None,
        };
        HostCall::Block(Box::pin(async move {
            let target = file_access::authorize_read(&ctx, &name, None)
                .await
                .map_err(permission_error)?;
            let (size, modified) = metadata(&target.absolute);
            Ok(file_value(
                ctx,
                record,
                name,
                target,
                requested_type.as_ref(),
                size,
                modified,
                None,
            ))
        }))
    })
    .into_value();
    let write_ctx = ctx.clone();
    let write_record = record.clone();
    let write = async_function("Bun.write", 2, move |args| {
        let ctx = write_ctx.clone();
        let record = write_record.clone();
        Box::pin(async move {
            supports("Bun.write", args.get(2), &["createPath"])?;
            let create_path = !matches!(args.get(2), Some(HostValue::Object(o)) if o.iter().any(|(k,v)| k == "createPath" && matches!(v, HostValue::Bool(false))));
            let destination = args.first().ok_or_else(|| {
                HostValue::error(
                    "TypeError",
                    "Bun.write expects a path or a BunFile to write to.",
                )
            })?;
            if let HostValue::Object(fields) = destination
                && let Some(method) = fields
                    .iter()
                    .find(|(k, _)| k == "write")
                    .map(|(_, v)| v.clone())
                && matches!(&method, HostValue::Function(function) if function.name() == "BunFile.write")
            {
                let data = args.get(1).cloned().unwrap_or(HostValue::Undefined);
                return call_value(method, vec![data, HostValue::Bool(create_path)]).await;
            }
            let (bytes, diff) = data_bytes(args.get(1)).await?;
            let name = path_arg(Some(destination))?;
            let target = file_access::resolve(&ctx, &name, Some(Kind::File));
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
    });
    let glob_ctx = ctx;
    let glob = HostFn::new("Bun.Glob", 1, move |args| {
        let pattern = match args.first() {
            Some(HostValue::String(s)) => s.clone(),
            _ => {
                return HostCall::Ready(Err(HostValue::error(
                    "TypeError",
                    "Bun.Glob expects a pattern string.",
                )));
            }
        };
        HostCall::Ready(Ok(glob_value(glob_ctx.clone(), pattern)))
    })
    .constructible()
    .into_value();
    let object = HostValue::Object(vec![
        ("file".into(), file),
        ("write".into(), write),
        ("Glob".into(), glob),
    ]);
    Arc::new(GlobalsExtension {
        name: "bun".into(),
        globals: vec![("Bun".into(), object)],
        modules: vec![("bun".into(), "Bun".into())],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_walk_returns_matching_files_and_honors_dot() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "a").unwrap();
        fs::write(dir.path().join("src/.hidden.rs"), "b").unwrap();

        let mut plain = Vec::new();
        walk_glob(
            dir.path(),
            Path::new(""),
            usize::MAX,
            false,
            &mut |rel, kind| {
                let shown = rel.to_string_lossy().replace('\\', "/");
                if kind.is_file() && glob_matches_with_dot("**/*.rs", &shown, false) {
                    plain.push(shown);
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(plain, ["src/a.rs"]);

        let mut dot = Vec::new();
        walk_glob(
            dir.path(),
            Path::new(""),
            usize::MAX,
            true,
            &mut |rel, kind| {
                let shown = rel.to_string_lossy().replace('\\', "/");
                if kind.is_file() && glob_matches_with_dot("**/*.rs", &shown, true) {
                    dot.push(shown);
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(dot.len(), 2);
    }

    #[test]
    fn file_type_uses_requested_type_and_extension_defaults() {
        assert_eq!(mime("note.txt", None), "text/plain;charset=utf-8");
        assert_eq!(mime("note.wasm", None), "application/wasm");
        assert_eq!(mime("note.bin", None), "application/octet-stream");
        assert_eq!(
            mime("note.txt", Some(&HostValue::String("custom/x".into()))),
            "custom/x"
        );
    }
}
