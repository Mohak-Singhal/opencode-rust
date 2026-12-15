//! Media object responses and the server-connect pairing handshake
//! (split from `handlers` for size).

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::app::App;
use crate::auth::session_cookie_name;
use crate::cors::is_allowed_request_origin;
use crate::error::ApiError;
use crate::generated::PairingSession;
use crate::router::{Call, respond};

const MEDIA_INLINE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// `If-None-Match` against a strong ETag: `*`, the tag, or the tag with a `W/` prefix, in a list.
fn matches_if_none_match(value: Option<&str>, etag: &str) -> bool {
    let Some(value) = value else { return false };
    value.split(',').any(|tag| {
        let t = tag.trim();
        let stripped = if t.len() >= 2 && t[..2].eq_ignore_ascii_case("w/") {
            &t[2..]
        } else {
            t
        };
        t == "*" || stripped == etag
    })
}

/// `Blob.ID` (`@opencode/schema/blob-store`): a descending timestamp then random characters.
pub(super) const BLOB_ID_PATTERN: &str = "^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$";

/// `makeMediaGet`: immutable caching, a strong ETag, always a download (2.2.7) with `nosniff` and the sandboxing
/// CSP, and the real type only for the image types browsers render safely.
pub(super) fn media_response(
    hash: &str,
    blob: crate::backend::MediaBlob,
    headers: &axum::http::HeaderMap,
) -> Response {
    let etag = format!("\"{hash}\"");
    let inline = MEDIA_INLINE_MIMES.contains(&blob.mime.as_str());
    let not_modified = matches_if_none_match(
        headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok()),
        &etag,
    );
    let mut res = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut res = (StatusCode::OK, blob.data).into_response();
        let ct = if inline {
            blob.mime.as_str()
        } else {
            "application/octet-stream"
        };
        if let Ok(v) = HeaderValue::from_str(ct) {
            res.headers_mut().insert(header::CONTENT_TYPE, v);
        }
        res
    };
    let h = res.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(crate::fsread::CONTENT_SECURITY_POLICY),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

/// `x-opencode-ticket: 1` and an allowed (or same-host) Origin, else `403 ForbiddenError`.
pub(crate) fn check_ticket_request(app: &App, call: &Call, message: &str) -> Result<(), ApiError> {
    let header_ok = call
        .headers
        .get("x-opencode-ticket")
        .is_some_and(|v| v.as_bytes() == b"1");
    if !header_ok || !is_allowed_request_origin(&call.headers, &app.cors) {
        return Err(ApiError::forbidden(message));
    }
    Ok(())
}

pub(super) fn server_connect(app: &App, call: &Call) -> Result<Response, ApiError> {
    let code = call.path_str("code", None)?;
    let browser = call
        .headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/html"));
    let token = if app.pairing.consume(&code) {
        app.auth.issue_session()
    } else {
        None
    };
    let Some(token) = token else {
        if !browser {
            return Err(ApiError::unauthorized(
                "Pairing link expired or already used",
            ));
        }
        return Err(ApiError::Text {
            status: StatusCode::UNAUTHORIZED,
            body: "This pairing link expired or was already used. Run `opencode pair` to get a new one.".into(),
        });
    };
    if !browser {
        return Ok(respond::bare(&PairingSession { token }));
    }
    let host = call.headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let cookie = format!(
        "{}={}; Max-Age={}; Path=/; HttpOnly; SameSite=Lax",
        session_cookie_name(host),
        token,
        crate::auth::SESSION_COOKIE_SECONDS
    );
    let mut res = StatusCode::FOUND.into_response();
    res.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(res)
}
