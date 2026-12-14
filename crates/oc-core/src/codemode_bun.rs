//! Filesystem-backed subset of upstream `core/codemode/bun.ts` for full Code Mode.

use std::{fs, path::Path, sync::Arc, time::UNIX_EPOCH};

use futures::future::BoxFuture;
use oc_codemode::host::{Extension, GlobalsExtension, HostCall, HostFn, HostValue};
use oc_tools::{
    ToolContext,
    file_access::{self, Kind, Target},
};
use parking_lot::Mutex;

mod file;
mod glob;

use file::{call_value, data_bytes, file_value, write_target};
use glob::glob_value;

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
mod tests;
