//! `GET /api/fs/read/*` response logic (spec 06 §8.5): ETag / Last-Modified / single Range, served as a sandboxed
//! download (`server/src/content-headers.ts`, 2.2.7).

mod headers;
mod range;
mod serve;

pub(crate) use headers::is_not_modified;

pub use headers::{CONTENT_SECURITY_POLICY, disposition, download_type, etag, http_date};
pub use range::{Range, parse_range};
pub use serve::{serve, serve_blob_content, serve_machine_file};

#[cfg(test)]
mod tests {
    use super::headers::{basename, matches_if_range};
    use super::serve::body;
    use super::*;
    use crate::backend::{FsFile, FsSource};
    use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
    use axum::response::Response;

    /// `fs.test.ts` "serves file reads as downloads with explicit content headers" (2.2.7).
    #[test]
    fn download_headers() {
        for (mime, served) in [
            ("text/html", "text/plain; charset=utf-8"),
            ("image/svg+xml", "text/plain; charset=utf-8"),
            ("application/xml", "text/plain; charset=utf-8"),
            ("text/xml", "text/plain; charset=utf-8"),
            ("text/javascript", "text/plain; charset=utf-8"),
            ("application/javascript", "text/plain; charset=utf-8"),
            ("application/x-javascript", "text/plain; charset=utf-8"),
            ("TEXT/HTML; charset=utf-8", "text/plain; charset=utf-8"),
            ("image/png", "image/png"),
            ("video/mp4", "video/mp4"),
            ("text/plain", "text/plain"),
            ("text/htmlx", "text/htmlx"),
            ("application/xml-dtd", "text/plain; charset=utf-8"),
            ("application/xmlx", "application/xmlx"),
        ] {
            assert_eq!(download_type(mime), served, "{mime}");
        }
        assert_eq!(disposition(""), "attachment");
        assert_eq!(
            disposition("clip.mp4"),
            "attachment; filename=\"clip.mp4\"; filename*=UTF-8''clip.mp4"
        );
        assert_eq!(
            disposition("naïve 100% (1).txt"),
            "attachment; filename=\"na_ve 100_ (1).txt\"; filename*=UTF-8''na%C3%AFve%20100%25%20%281%29.txt"
        );
        assert_eq!(
            disposition("a\"b\\c*'~!.txt"),
            "attachment; filename=\"a_b_c*'~!.txt\"; filename*=UTF-8''a%22b%5Cc%2A%27~!.txt"
        );
        assert_eq!(
            disposition("😀.png"),
            "attachment; filename=\"__.png\"; filename*=UTF-8''%F0%9F%98%80.png"
        );
        assert_eq!(basename("dir/sub/file.txt"), "file.txt");
        assert_eq!(basename("dir/sub/"), "sub");
        assert_eq!(basename(""), "");
    }

    #[test]
    fn ranges() {
        assert_eq!(
            parse_range("bytes=0-4", 10),
            Range::Partial { start: 0, end: 4 }
        );
        assert_eq!(
            parse_range("bytes=5-", 10),
            Range::Partial { start: 5, end: 9 }
        );
        assert_eq!(
            parse_range("bytes=-3", 10),
            Range::Partial { start: 7, end: 9 }
        );
        assert_eq!(
            parse_range("bytes=-30", 10),
            Range::Partial { start: 0, end: 9 }
        );
        assert_eq!(
            parse_range("bytes=2-100", 10),
            Range::Partial { start: 2, end: 9 }
        );
        assert_eq!(parse_range("bytes=-0", 10), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=10-", 10), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=5-2", 10), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=-1", 0), Range::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-1,3-4", 10), Range::Full);
        assert_eq!(parse_range("bytes=-", 10), Range::Full);
        assert_eq!(parse_range("items=0-1", 10), Range::Full);
        assert_eq!(
            parse_range("  BYTES= 1 - 2 ", 10),
            Range::Partial { start: 1, end: 2 }
        );
    }

    #[test]
    fn etags_and_conditionals() {
        assert_eq!(etag(255, Some(4096)), "W/\"ff-1000\"");
        assert_eq!(etag(0, None), "W/\"0-0\"");
        let e = etag(10, Some(1000));
        let lm = http_date(1_760_000_000_000);
        assert_eq!(lm, "Thu, 09 Oct 2025 08:53:20 GMT");
        let mut h = HeaderMap::new();
        h.insert(
            "if-none-match",
            HeaderValue::from_str(&format!("\"x\", {}", &e[2..])).unwrap(),
        );
        assert!(is_not_modified(&h, &e, Some(&lm)));
        let mut h = HeaderMap::new();
        h.insert("if-modified-since", HeaderValue::from_str(&lm).unwrap());
        assert!(is_not_modified(&h, &e, Some(&lm)));
        assert!(matches_if_range(Some(&e), &e, Some(&lm)));
        assert!(matches_if_range(Some(&lm), &e, Some(&lm)));
        assert!(!matches_if_range(Some("\"other\""), &e, Some(&lm)));
    }

    fn header<'a>(res: &'a axum::response::Response, name: &str) -> Option<&'a str> {
        res.headers().get(name).and_then(|v| v.to_str().ok())
    }

    async fn body_text(res: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn blob_fixture() -> (tempfile::TempDir, crate::backend::BlobFile, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stored-bytes");
        std::fs::write(&path, b"0123456789").unwrap();
        let id = "blob_0123456789abcdefABCDEF".to_string();
        (
            dir,
            crate::backend::BlobFile {
                path,
                mime: "video/mp4".to_string(),
                bytes: 10,
            },
            id,
        )
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    /// `makeBlobGet` over HTTP-shaped responses: the ID is the strong ETag, caching is immutable,
    /// `If-None-Match` answers 304, one range answers 206, an unsatisfiable range 416.
    #[tokio::test]
    async fn blob_content_serves_etag_range_304_and_416() {
        let (_dir, blob, id) = blob_fixture();
        let etag = format!("\"{id}\"");

        let res = serve_blob_content(&HeaderMap::new(), &id, blob.clone()).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(header(&res, "etag"), Some(etag.as_str()));
        assert_eq!(
            header(&res, "cache-control"),
            Some("private, max-age=31536000, immutable")
        );
        assert_eq!(header(&res, "accept-ranges"), Some("bytes"));
        assert_eq!(header(&res, "content-length"), Some("10"));
        assert_eq!(body_text(res).await, "0123456789");

        // Strong and weak `If-None-Match` both answer 304 with no body.
        for inm in [etag.clone(), format!("W/{etag}"), "*".to_string()] {
            let res =
                serve_blob_content(&headers(&[("if-none-match", &inm)]), &id, blob.clone()).await;
            assert_eq!(res.status(), StatusCode::NOT_MODIFIED, "{inm}");
            assert_eq!(header(&res, "etag"), Some(etag.as_str()));
            assert_eq!(body_text(res).await, "");
        }
        let res = serve_blob_content(
            &headers(&[("if-none-match", "\"other\"")]),
            &id,
            blob.clone(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);

        // Single ranges: explicit, open-ended, suffix.
        for (range, want_range, want_body) in [
            ("bytes=2-5", "bytes 2-5/10", "2345"),
            ("bytes=8-", "bytes 8-9/10", "89"),
            ("bytes=-3", "bytes 7-9/10", "789"),
        ] {
            let res = serve_blob_content(&headers(&[("range", range)]), &id, blob.clone()).await;
            assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(header(&res, "content-range"), Some(want_range));
            assert_eq!(body_text(res).await, want_body, "{range}");
        }

        // Unsatisfiable range: 416 with `bytes */N`.
        let res =
            serve_blob_content(&headers(&[("range", "bytes=20-30")]), &id, blob.clone()).await;
        assert_eq!(res.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header(&res, "content-range"), Some("bytes */10"));

        // `If-Range` gates the range on the strong ETag.
        let res = serve_blob_content(
            &headers(&[("range", "bytes=2-5"), ("if-range", "\"other\"")]),
            &id,
            blob.clone(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(body_text(res).await, "0123456789");

        let res = serve_blob_content(
            &headers(&[("range", "bytes=2-5"), ("if-range", &etag)]),
            &id,
            blob,
        )
        .await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(body_text(res).await, "2345");
    }

    /// The same validator/range behaviour for a machine file served with `download` headers.
    #[tokio::test]
    async fn machine_file_serves_range_and_304() {
        let file = crate::backend::MachineFile {
            name: "clip.mp4".to_string(),
            mime: "video/mp4".to_string(),
            bytes: bytes::Bytes::from_static(b"0123456789"),
            mtime_ms: Some(1_760_000_000_000),
        };
        let weak = etag(10, Some(1_760_000_000_000));

        let res = serve_machine_file(
            &Method::GET,
            &headers(&[("range", "bytes=0-3")]),
            file.clone(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&res, "content-range"), Some("bytes 0-3/10"));
        assert_eq!(header(&res, "etag"), Some(weak.as_str()));
        assert_eq!(body_text(res).await, "0123");

        let res = serve_machine_file(
            &Method::GET,
            &headers(&[("if-none-match", &weak)]),
            file.clone(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::NOT_MODIFIED);

        let res =
            serve_machine_file(&Method::GET, &headers(&[("range", "bytes=99-100")]), file).await;
        assert_eq!(res.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header(&res, "content-range"), Some("bytes */10"));
    }

    /// `serve` (fs.read / workspace files): weak ETag from size+mtime, `If-Modified-Since` 304, range.
    #[tokio::test]
    async fn fs_file_serves_validators_and_range() {
        let make_file = || FsFile {
            size: 10,
            mtime_ms: Some(1_760_000_000_000),
            mime: "text/plain".to_string(),
            source: FsSource::Bytes(bytes::Bytes::from_static(b"0123456789")),
        };
        let lm = http_date(1_760_000_000_000);

        let res = serve(
            &Method::GET,
            &headers(&[("if-modified-since", &lm)]),
            make_file(),
            "/tmp/note.txt",
        )
        .await;
        assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(header(&res, "content-length"), None);

        let res = serve(
            &Method::GET,
            &headers(&[("range", "bytes=4-6")]),
            make_file(),
            "/tmp/note.txt",
        )
        .await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&res, "content-range"), Some("bytes 4-6/10"));
        assert_eq!(body_text(res).await, "456");
    }

    #[tokio::test]
    async fn fs_file_streams_from_the_already_open_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        std::fs::write(&path, b"0123456789").unwrap();
        let opened = std::fs::File::open(&path).unwrap();
        let file = FsFile {
            size: 10,
            mtime_ms: None,
            mime: "text/plain".to_string(),
            source: FsSource::Open(opened),
        };
        // Replacing the pathname after the backend opened it must not redirect this response.
        std::fs::rename(&path, dir.path().join("replaced.txt")).unwrap();
        std::fs::write(&path, b"XXXXXXXXXX").unwrap();
        let res = serve(
            &Method::GET,
            &headers(&[("range", "bytes=2-5")]),
            file,
            "/tmp/note.txt",
        )
        .await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&res, "content-range"), Some("bytes 2-5/10"));
        assert_eq!(body_text(res).await, "2345");
    }
}
