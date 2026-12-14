//! The serve entry points: files, machine files and blobs, with validators and range support.

use super::headers::{
    download, etag, header_str, http_date, is_not_modified, matches_if_range, strip_weak,
};
use super::range::{Range, parse_range};
use crate::backend::{FsFile, FsSource};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Serve a file with validators and range support, as a download of `path` (the requested path).
pub async fn serve(method: &Method, headers: &HeaderMap, file: FsFile, path: &str) -> Response {
    let FsFile {
        size,
        mtime_ms,
        mime,
        source,
    } = file;
    let etag = etag(size, mtime_ms);
    let last_modified = mtime_ms.map(http_date);
    let validators = |h: &mut HeaderMap| {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-transform"),
        );
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Some(lm) = &last_modified
            && let Ok(v) = HeaderValue::from_str(lm)
        {
            h.insert(header::LAST_MODIFIED, v);
        }
    };
    if is_not_modified(headers, &etag, last_modified.as_deref()) {
        let mut res = StatusCode::NOT_MODIFIED.into_response();
        validators(res.headers_mut());
        download(res.headers_mut(), path, &mime);
        return res;
    }
    let range_header = if method == Method::GET {
        header_str(headers, "range")
    } else {
        None
    };
    let range = match range_header {
        Some(r)
            if matches_if_range(
                header_str(headers, "if-range"),
                &etag,
                last_modified.as_deref(),
            ) =>
        {
            parse_range(r, size)
        }
        _ => Range::Full,
    };
    if range == Range::Unsatisfiable {
        // `HttpServerResponse.empty`: Node frames the empty answer chunked, without a content-length.
        let mut res = (
            StatusCode::RANGE_NOT_SATISFIABLE,
            crate::webui::unsized_body(bytes::Bytes::new()),
        )
            .into_response();
        res.extensions_mut().insert(crate::webui::Bodiless);
        let h = res.headers_mut();
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&format!("bytes */{}", size)) {
            h.insert(header::CONTENT_RANGE, v);
        }
        return res;
    }
    let (status, offset, length) = match range {
        Range::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        _ => (StatusCode::OK, 0, size),
    };
    let body = match body(source, offset, length).await {
        Ok(b) => b,
        Err(e) => {
            return crate::error::ApiError::defect(format!("fs.read failed to open file: {e}"))
                .into_response();
        }
    };
    let mut res = (status, body).into_response();
    let h = res.headers_mut();
    validators(h);
    download(h, path, &mime);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Range::Partial { start, end } = range
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    res
}

/// `makeBlobGet`: one immutable blob named by its ID, always a download, with a strong ETag, a week of private
/// caching, `If-None-Match` (304), and a single `bytes=` range that only a strong `If-Range` match allows.
/// Serve a file a machine or workspace already gave us, with the same validators and range support as `serve`.
pub async fn serve_machine_file(
    method: &Method,
    headers: &HeaderMap,
    file: crate::backend::MachineFile,
) -> Response {
    let size = file.bytes.len() as u64;
    let etag = etag(size, file.mtime_ms);
    let last_modified = file.mtime_ms.map(http_date);
    let validators = |h: &mut HeaderMap| {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-transform"),
        );
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Some(lm) = &last_modified
            && let Ok(v) = HeaderValue::from_str(lm)
        {
            h.insert(header::LAST_MODIFIED, v);
        }
    };
    if is_not_modified(headers, &etag, last_modified.as_deref()) {
        let mut res = StatusCode::NOT_MODIFIED.into_response();
        validators(res.headers_mut());
        download(res.headers_mut(), &file.name, &file.mime);
        return res;
    }
    let range_header = if method == Method::GET {
        header_str(headers, "range")
    } else {
        None
    };
    let range = match range_header {
        Some(r)
            if matches_if_range(
                header_str(headers, "if-range"),
                &etag,
                last_modified.as_deref(),
            ) =>
        {
            parse_range(r, size)
        }
        _ => Range::Full,
    };
    if range == Range::Unsatisfiable {
        let mut res = (
            StatusCode::RANGE_NOT_SATISFIABLE,
            crate::webui::unsized_body(bytes::Bytes::new()),
        )
            .into_response();
        res.extensions_mut().insert(crate::webui::Bodiless);
        let h = res.headers_mut();
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        return res;
    }
    let (status, start, end) = match range {
        Range::Partial { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            start as usize,
            end as usize + 1,
        ),
        _ => (StatusCode::OK, 0, file.bytes.len()),
    };
    let slice = file.bytes.slice(start..end);
    let mut res = (status, slice).into_response();
    let h = res.headers_mut();
    validators(h);
    download(h, &file.name, &file.mime);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Range::Partial { start, end } = range
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    res
}

pub async fn serve_blob_content(
    headers: &HeaderMap,
    id: &str,
    blob: crate::backend::BlobFile,
) -> Response {
    // The ID names one immutable sequence of bytes, so it is the strong ETag.
    let etag = format!("\"{id}\"");
    let common = |h: &mut HeaderMap| {
        download(h, "", &blob.mime);
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    };
    let not_modified = header_str(headers, "if-none-match").is_some_and(|inm| {
        inm.split(',')
            .any(|t| t.trim() == "*" || strip_weak(t) == etag)
    });
    if not_modified {
        let mut res = StatusCode::NOT_MODIFIED.into_response();
        common(res.headers_mut());
        return res;
    }
    let range = match header_str(headers, "if-range") {
        Some(ir) if ir.trim() != etag => Range::Full,
        _ => header_str(headers, "range").map_or(Range::Full, |r| parse_range(r, blob.bytes)),
    };
    if range == Range::Unsatisfiable {
        let mut res = (
            StatusCode::RANGE_NOT_SATISFIABLE,
            crate::webui::unsized_body(bytes::Bytes::new()),
        )
            .into_response();
        res.extensions_mut().insert(crate::webui::Bodiless);
        let h = res.headers_mut();
        common(h);
        if let Ok(v) = HeaderValue::from_str(&format!("bytes */{}", blob.bytes)) {
            h.insert(header::CONTENT_RANGE, v);
        }
        return res;
    }
    let (status, offset, length) = match range {
        Range::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        _ => (StatusCode::OK, 0, blob.bytes),
    };
    let body = match body(FsSource::Path(blob.path.clone()), offset, length).await {
        Ok(b) => b,
        Err(e) => {
            return crate::error::ApiError::defect(format!("blob.get failed to open file: {e}"))
                .into_response();
        }
    };
    let mut res = (status, body).into_response();
    let h = res.headers_mut();
    common(h);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Range::Partial { start, end } = range
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{}", blob.bytes))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    res
}

pub(super) async fn body(source: FsSource, offset: u64, length: u64) -> std::io::Result<Body> {
    if length == 0 {
        return Ok(Body::empty());
    }
    match source {
        FsSource::Bytes(b) => {
            let start = (offset as usize).min(b.len());
            let end = (start + length as usize).min(b.len());
            Ok(Body::from(b.slice(start..end)))
        }
        FsSource::Path(p) => {
            let mut f = tokio::fs::File::open(p).await?;
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            let reader = f.take(length);
            Ok(Body::from_stream(tokio_util_stream(reader)))
        }
        FsSource::Open(file) => {
            let mut f = tokio::fs::File::from_std(file);
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            let reader = f.take(length);
            Ok(Body::from_stream(tokio_util_stream(reader)))
        }
    }
}

fn tokio_util_stream<R: tokio::io::AsyncRead + Send + Unpin + 'static>(
    reader: R,
) -> impl futures::Stream<Item = std::io::Result<bytes::Bytes>> + Send {
    futures::stream::unfold(reader, |mut r| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(bytes::Bytes::from(buf)), r))
            }
            Err(e) => Some((Err(e), r)),
        }
    })
}
