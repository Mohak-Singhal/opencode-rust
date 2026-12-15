//! List cursors (split from `handlers` for size): sessions/message cursor
//! encode/decode and WHATWG pathname resolution.

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::json;

use axum::response::Response;

use crate::app::App;
use crate::backend::{
    CursorDirection, MessageCursor, ParentFilter, SessionListAnchor, SessionListQuery,
    SessionListRequest,
};
use crate::error::ApiError;
use crate::generated::{SessionInfo, SessionMessageListOrder};
use crate::router::Call;
use crate::router::respond;

fn b64url_decode(input: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(input.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(input))
        .ok()
}

/// Decode a `SessionsCursor` (base64url JSON with an `anchor`).
pub(crate) fn decode_sessions_cursor(input: &str) -> Option<SessionListQuery> {
    let bytes = b64url_decode(input)?;
    let q: SessionListQuery = serde_json::from_slice(&bytes).ok()?;
    q.anchor.as_ref()?;
    Some(q)
}

/// Encode a `SessionsCursor` from the page query and an anchor. The query keeps only the
/// fields of the union member it matches (directory > project > all), like upstream.
pub(crate) fn encode_sessions_cursor(
    query: &SessionListQuery,
    anchor: SessionListAnchor,
) -> String {
    let mut q = query.clone();
    if q.directory.is_some() {
        q.project = None;
        q.subpath = None;
    } else if q.project.is_none() {
        q.subpath = None;
    }
    q.anchor = Some(anchor);
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&q).unwrap_or_default())
}

pub(super) async fn session_list(app: &App, call: &Call) -> Result<Response, ApiError> {
    // Query decode first (all fields), like the schema decoder.
    let limit = call.query_pos_int("limit", None)?.unwrap_or(50);
    let order = call.query_enum("order", r#""asc" | "desc""#)?;
    let search = call.query_str("search", None)?;
    let parent_id = match call.query_raw("parentID") {
        None => None,
        Some(v) => Some(ParentFilter::parse(v).ok_or_else(|| {
            // Union(Session.ID, "null"): a string selects the Session.ID member, whose check fails.
            ApiError::schema(
                "Query",
                "Expected a string starting with \"ses\"\n  at [\"parentID\"]",
            )
        })?),
    };
    let archived = call.query_bool("archived")?;
    let directory = call.query_str("directory", None)?;
    // `AbsolutePath` has no check: upstream fails later with a defect (500 `UnknownError` with a ref).
    if directory
        .as_deref()
        .is_some_and(|d| !std::path::Path::new(d).has_root())
    {
        return Err(ApiError::defect("relative session list directory"));
    }
    let project = call.query_str("project", None)?;
    let subpath = call.query_str("subpath", None)?;
    let cursor = call.query_str("cursor", None)?;
    let query = match cursor {
        Some(c) => {
            decode_sessions_cursor(&c).ok_or_else(|| ApiError::invalid_cursor("Invalid cursor"))?
        }
        None => SessionListQuery {
            order,
            search,
            parent_id,
            archived,
            directory,
            project,
            subpath,
            anchor: None,
        },
    };
    let sessions = app
        .backend
        .session_list(
            &call.ctx,
            SessionListRequest {
                limit,
                query: query.clone(),
            },
        )
        .await?;
    let mut base = query;
    base.anchor = None;
    let anchor = |s: &SessionInfo, direction| SessionListAnchor {
        id: s.id.clone(),
        time: s.time.updated as i64,
        direction,
    };
    let previous = sessions
        .first()
        .map(|s| encode_sessions_cursor(&base, anchor(s, CursorDirection::Previous)));
    let next = sessions
        .last()
        .map(|s| encode_sessions_cursor(&base, anchor(s, CursorDirection::Next)));
    Ok(respond::bare(&json!({
        "data": sessions,
        "cursor": { "previous": previous, "next": next },
    })))
}

pub(super) fn encode_message_cursor(
    id: &str,
    order: SessionMessageListOrder,
    direction: CursorDirection,
) -> String {
    let v = json!({ "id": id, "order": order, "direction": direction });
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&v).unwrap_or_default())
}

pub(super) fn decode_message_cursor(
    input: &str,
) -> Option<(MessageCursor, SessionMessageListOrder)> {
    #[derive(serde::Deserialize)]
    struct Raw {
        id: String,
        order: SessionMessageListOrder,
        direction: CursorDirection,
    }
    let raw: Raw = serde_json::from_slice(&b64url_decode(input)?).ok()?;
    if !raw.id.starts_with("msg_") {
        return None;
    }
    Some((
        MessageCursor {
            id: raw.id,
            direction: raw.direction,
        },
        raw.order,
    ))
}

/// The pathname the WHATWG URL parser makes of `path`: `.`/`..` segments, also percent-encoded (`%2e`), are
/// resolved; a dot segment at the end leaves a trailing slash.
pub(super) fn whatwg_pathname(path: &str) -> String {
    let single = |s: &str| s == "." || s.eq_ignore_ascii_case("%2e");
    let double = |s: &str| {
        let l = s.to_ascii_lowercase();
        matches!(l.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e")
    };
    let raw: Vec<&str> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, seg) in raw.iter().enumerate() {
        let last = i + 1 == raw.len();
        if double(seg) {
            out.pop();
            if last {
                out.push("");
            }
        } else if single(seg) {
            if last {
                out.push("");
            }
        } else {
            out.push(seg);
        }
    }
    format!("/{}", out.join("/"))
}
