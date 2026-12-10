//! Hand-written handlers for operations the generic dispatcher does not cover.

use axum::extract::ws::WebSocketUpgrade;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use crate::app::App;
use crate::auth::{PAIRING_TTL_SECONDS, TICKET_TTL_SECONDS, TicketScope, session_cookie_name};
use crate::backend::{
    CursorDirection, EventSubscribeRequest, FsReadRequest, MessageCursor, ParentFilter,
    SessionListAnchor, SessionListQuery, SessionListRequest, SessionMessageListRequest,
};
use crate::cors::is_allowed_request_origin;
use crate::error::ApiError;
use crate::generated::{
    ExperimentalMediaGetRequest, ExperimentalPersistentPtyGetRequest,
    ExperimentalSessionLogRequest, Op, OpMeta, PairingCode, PairingSession, PtyGetRequest,
    PtyTicketConnectToken, SessionInfo, SessionMessageListOrder,
};
use crate::location::decode_uri_component;
use crate::router::{Call, respond};

pub(crate) async fn special(
    app: &App,
    meta: &'static OpMeta,
    call: Call,
    uri: Uri,
    ws: Option<WebSocketUpgrade>,
) -> Result<Response, ApiError> {
    match meta.op {
        Op::ServerPair => {
            let code = app.pairing.issue();
            Ok(respond::bare(&PairingCode {
                code,
                expires_in: PAIRING_TTL_SECONDS,
            }))
        }
        Op::ServerConnect => server_connect(app, &call),
        Op::SessionList => session_list(app, &call).await,
        Op::SessionMessageList => session_message_list(app, &call).await,
        Op::ExperimentalSessionLog => {
            let req = ExperimentalSessionLogRequest {
                session_id: call.path_str("sessionID", Some("^ses"))?,
                after: call.query_int("after", Some(0), None)?,
                follow: call.query_bool("follow")?,
            };
            let stream = app.backend.experimental_session_log(&call.ctx, req).await?;
            Ok(crate::sse::session_log_response(stream))
        }
        Op::EventSubscribe => {
            let types = event_types(&call)?;
            let sub = app
                .backend
                .event_subscribe(&call.ctx, EventSubscribeRequest { location: None })
                .await?;
            // The stream's own ID addresses it to `experimental.space.subscribe`, which then sends it events.
            let spaces = crate::backend::Spaces::spaces(&*app.backend);
            let open: crate::sse::StreamOpen = std::sync::Arc::new(move |id, send| {
                let stream = id.to_string();
                match &spaces {
                    Some(spaces) => {
                        spaces.attach(
                            &stream,
                            std::sync::Arc::new(move |event| {
                                if let Ok(value) = serde_json::to_value(&event) {
                                    send(value);
                                }
                            }),
                        );
                    }
                    None => tracing::debug!(
                        "the backend holds no space store: the stream has no spaces"
                    ),
                }
            });
            Ok(crate::sse::event_response_with_open(sub, types, open))
        }
        Op::ExperimentalMachineFileRead => {
            let req = crate::generated::ExperimentalMachineFileReadRequest {
                path: crate::router::required(call.query_str("path", None)?, "path")?,
                ticket: call.query_str("ticket", None)?,
            };
            let file = app
                .backend
                .experimental_machine_file_read(&call.ctx, req)
                .await?;
            Ok(crate::fsread::serve_machine_file(&call.method, &call.headers, file).await)
        }
        Op::ExperimentalMediaGet => {
            let hash = call.path_str("hash", Some("^[0-9a-f]{64}$"))?;
            let blob = app
                .backend
                .experimental_media_get(
                    &call.ctx,
                    ExperimentalMediaGetRequest { hash: hash.clone() },
                )
                .await?;
            Ok(media_response(&hash, blob, &call.headers))
        }
        Op::ExperimentalBlobContent => {
            let blob_id = call.path_str("blobID", Some(BLOB_ID_PATTERN))?;
            let req = crate::generated::ExperimentalBlobContentRequest {
                blob_id: blob_id.clone(),
            };
            let blob = app
                .backend
                .experimental_blob_content(&call.ctx, req)
                .await?;
            Ok(crate::fsread::serve_blob_content(&call.headers, &blob_id, blob).await)
        }
        Op::ExperimentalBrowserTunnel => browser_tunnel(app, &call, uri, ws).await,
        Op::ExperimentalMachineLink => machine_link(app, &call, ws).await,
        Op::ExperimentalArtifactsView => {
            let artifact_id = call.path_str("artifactID", Some("^art_"))?;
            // The raw (still percent-encoded) path parameter, as upstream re-encodes the decoded one.
            let prefix = format!("/api/experimental/artifacts/{artifact_id}/view");
            // `new URL(request.url).pathname`: dot segments (also percent-encoded ones) resolved.
            let pathname = whatwg_pathname(uri.path());
            let pathname = pathname.as_str();
            let bare = pathname == prefix;
            let path = pathname
                .strip_prefix(&format!("{prefix}/"))
                .filter(|raw| !raw.is_empty())
                .map(|raw| decode_uri_component(raw).unwrap_or_else(|| raw.to_string()));
            let search = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
            let req = crate::backend::ArtifactViewRequest {
                artifact_id,
                path,
                bare,
                search,
            };
            match app
                .backend
                .experimental_artifacts_view(&call.ctx, req)
                .await?
            {
                crate::backend::ArtifactView::Redirect(location) => {
                    let mut res = StatusCode::PERMANENT_REDIRECT.into_response();
                    if let Ok(v) = HeaderValue::from_str(&location) {
                        res.headers_mut().insert(header::LOCATION, v);
                    }
                    Ok(res)
                }
                crate::backend::ArtifactView::File { mime, data } => {
                    let mut res = (StatusCode::OK, data).into_response();
                    let h = res.headers_mut();
                    if let Ok(v) = HeaderValue::from_str(&mime) {
                        h.insert(header::CONTENT_TYPE, v);
                    }
                    h.insert(
                        header::ACCESS_CONTROL_ALLOW_ORIGIN,
                        HeaderValue::from_static("*"),
                    );
                    h.insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, no-cache"),
                    );
                    h.insert(
                        header::CONTENT_SECURITY_POLICY,
                        HeaderValue::from_static("sandbox allow-scripts"),
                    );
                    h.insert(
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    );
                    Ok(res)
                }
            }
        }
        Op::ExperimentalSkillFile => {
            let skill_id = call.path_str("skillID", None)?;
            let raw_path = uri
                .path()
                .split("/api/experimental/skill/")
                .nth(1)
                .and_then(|tail| tail.split_once("/file/").map(|(_, path)| path))
                .unwrap_or("");
            let path =
                decode_uri_component(raw_path).ok_or_else(|| ApiError::file_not_found(raw_path))?;
            let out = app
                .backend
                .experimental_skill_file(
                    &call.ctx,
                    crate::backend::SkillFileRequest { skill_id, path },
                )
                .await?;
            let mut res = (StatusCode::OK, out).into_response();
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            Ok(res)
        }
        Op::FsRead => {
            let raw = uri
                .path()
                .get("/api/fs/read/".len()..)
                .unwrap_or("")
                .to_string();
            let path =
                decode_uri_component(&raw).ok_or_else(|| ApiError::file_not_found(raw.clone()))?;
            let file = app
                .backend
                .fs_read(&call.ctx, FsReadRequest { path: path.clone() })
                .await?;
            Ok(crate::fsread::serve(&call.method, &call.headers, file, &path).await)
        }
        Op::PtyConnectToken => {
            let pty_id = call.path_str("ptyID", Some("^pty"))?;
            check_ticket_request(app, &call, "Invalid PTY connect token request")?;
            app.backend
                .pty_get(
                    &call.ctx,
                    PtyGetRequest {
                        pty_id: pty_id.clone(),
                    },
                )
                .await?;
            let ticket = app.tickets.issue(TicketScope::pty(
                &pty_id,
                Some(call.ctx.location.directory.clone()),
                call.ctx.location.workspace_id.clone(),
            ));
            Ok(respond::location(
                &call.ctx,
                &PtyTicketConnectToken {
                    ticket,
                    expires_in: TICKET_TTL_SECONDS,
                },
            ))
        }
        Op::ExperimentalPersistentPtyConnectToken => {
            let pty_id = call.path_str("ptyID", Some("^pty"))?;
            check_ticket_request(app, &call, "Invalid persistent PTY connect token request")?;
            app.backend
                .experimental_persistent_pty_get(
                    &call.ctx,
                    ExperimentalPersistentPtyGetRequest {
                        pty_id: pty_id.clone(),
                    },
                )
                .await?;
            let ticket = app.tickets.issue(TicketScope::pty(&pty_id, None, None));
            Ok(respond::data(&PtyTicketConnectToken {
                ticket,
                expires_in: TICKET_TTL_SECONDS,
            }))
        }
        Op::ExperimentalMcpClientToken => crate::mcp_client::token(app, &call),
        Op::ExperimentalMcpClient => crate::mcp_client::connect(app, call, ws).await,
        Op::PtyConnect => crate::pty::connect(app, call, ws).await,
        Op::ExperimentalPersistentPtyConnect => crate::pty::persistent_connect(app, call, ws).await,
        other => Err(ApiError::defect(format!(
            "no special handler for {other:?}"
        ))),
    }
}

async fn browser_tunnel(
    app: &App,
    call: &Call,
    uri: Uri,
    ws: Option<WebSocketUpgrade>,
) -> Result<Response, ApiError> {
    // The WS endpoint answers plain HTTP with a bare 400 before any ticket/auth
    // handling (upstream HttpApi ws dispatch rejects non-upgrades up front).
    if ws.is_none() {
        return Err(ApiError::Empty(StatusCode::BAD_REQUEST));
    }
    // Tickets travel only in the header. Reject any query string so credentials can never leak
    // into access logs or referrers, and require the browser's origin check before preparation.
    let ticket = call
        .headers
        .get("x-opencode-browser-ticket")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .ok_or_else(|| ApiError::unauthorized("Invalid browser tunnel ticket"))?;
    if uri.query().is_some() || !is_allowed_request_origin(&call.headers, &app.cors) {
        return Err(ApiError::forbidden("Invalid browser tunnel request"));
    }
    let session_id = call
        .headers
        .get("x-opencode-browser-session")
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.starts_with("ses") && value.len() <= 128)
        .ok_or_else(|| ApiError::unauthorized("Invalid browser tunnel binding"))?;
    let connection_id = call
        .headers
        .get("x-opencode-browser-connection")
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 256
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or_else(|| ApiError::unauthorized("Invalid browser tunnel binding"))?;
    let protocol = call
        .headers
        .get("x-opencode-browser-protocol")
        .and_then(|value| value.to_str().ok())
        .filter(|value| *value == "1")
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| ApiError::invalid_request("Unsupported browser tunnel protocol"))?;
    let ws = ws.ok_or_else(|| ApiError::invalid_request("WebSocket upgrade required"))?;
    let session = app
        .backend
        .experimental_browser_tunnel(
            &call.ctx,
            crate::backend::BrowserTunnelRequest {
                ticket: ticket.to_string(),
                session_id: session_id.to_string(),
                connection_id: connection_id.to_string(),
                protocol,
            },
        )
        .await?;
    Ok(ws.on_upgrade(move |socket| async move { session.run(socket).await }))
}

async fn machine_link(
    app: &App,
    call: &Call,
    ws: Option<WebSocketUpgrade>,
) -> Result<Response, ApiError> {
    let ws = ws.ok_or(ApiError::Empty(StatusCode::NOT_FOUND))?;
    let session = app.backend.experimental_machine_link_ws(&call.ctx).await?;
    Ok(ws.on_upgrade(move |socket| async move { session.run(socket).await }))
}

/// `?types=` of `event.subscribe`: `Schema.ArrayEnsure(Union(Literals(<public types>), "rpc.${string}"))`.
/// `server.connected` is not a member, so asking for it fails like any unknown type.
fn event_types(call: &Call) -> Result<Option<Vec<String>>, ApiError> {
    let values: Vec<&str> = call
        .query
        .iter()
        .filter(|(k, _)| k == "types")
        .map(|(_, v)| v.as_str())
        .collect();
    if values.is_empty() {
        return Ok(None);
    }
    // Effect's issue for one item: the literal union, then the `rpc.${string}` template literal.
    let issue = |at: &str| {
        let literals = crate::sse::PUBLIC_EVENT_TYPES
            .iter()
            .map(|t| format!("{t:?}"))
            .collect::<Vec<_>>()
            .join(" | ");
        format!(
            "Expected {literals}\n  at {at}\nExpected a string matching template literal parts\n  at {at}"
        )
    };
    let valid = |v: &str| crate::sse::PUBLIC_EVENT_TYPES.contains(&v) || v.starts_with("rpc.");
    if let [single] = values.as_slice() {
        // A single value fails both members of `ArrayEnsure`: the item itself and the one-element array.
        if !valid(single) {
            return Err(ApiError::schema(
                "Query",
                format!("{}\n{}", issue("[\"types\"]"), issue("[\"types\"][0]")),
            ));
        }
    } else if let Some(index) = values.iter().position(|v| !valid(v)) {
        return Err(ApiError::schema(
            "Query",
            issue(&format!("[\"types\"][{index}]")),
        ));
    }
    Ok(Some(values.into_iter().map(str::to_string).collect()))
}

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
const BLOB_ID_PATTERN: &str = "^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$";

/// `makeMediaGet`: immutable caching, a strong ETag, always a download (2.2.7) with `nosniff` and the sandboxing
/// CSP, and the real type only for the image types browsers render safely.
fn media_response(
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

fn server_connect(app: &App, call: &Call) -> Result<Response, ApiError> {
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
        crate::auth::SESSION_TTL_SECONDS
    );
    let mut res = StatusCode::FOUND.into_response();
    res.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(res)
}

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

async fn session_list(app: &App, call: &Call) -> Result<Response, ApiError> {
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

fn encode_message_cursor(
    id: &str,
    order: SessionMessageListOrder,
    direction: CursorDirection,
) -> String {
    let v = json!({ "id": id, "order": order, "direction": direction });
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&v).unwrap_or_default())
}

fn decode_message_cursor(input: &str) -> Option<(MessageCursor, SessionMessageListOrder)> {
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
fn whatwg_pathname(path: &str) -> String {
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

/// `wantsMediaRefs` (server/src/media-uri.ts): the client listed `experimental-media-uri` in
/// `X-OpenCode-Capabilities`, so message and inbox reads may leave stored media as `media:` refs.
pub(crate) fn wants_media_refs(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-opencode-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|token| {
                token
                    .trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
                    .eq_ignore_ascii_case("experimental-media-uri")
            })
        })
}

async fn session_message_list(app: &App, call: &Call) -> Result<Response, ApiError> {
    let session_id = call.path_str("sessionID", Some("^ses"))?;
    let limit = call.query_int("limit", Some(1), Some(200))?.unwrap_or(50);
    let order_q: Option<SessionMessageListOrder> = call.query_enum("order", r#""asc" | "desc""#)?;
    let cursor = call.query_str("cursor", None)?.filter(|c| !c.is_empty());
    let r#type = call.query_enum(
        "type",
        r#""agent-switched" | "model-switched" | "location-switched" | "user" | "synthetic" | "system" | "skill" | "shell" | "assistant" | "compaction" | "idle""#,
    )?;
    if cursor.is_some() && order_q.is_some() {
        return Err(ApiError::invalid_cursor(
            "Cursor cannot be combined with order",
        ));
    }
    let decoded = match &cursor {
        Some(c) => Some(
            decode_message_cursor(c).ok_or_else(|| ApiError::invalid_cursor("Invalid cursor"))?,
        ),
        None => None,
    };
    let order = decoded
        .as_ref()
        .map(|d| d.1)
        .or(order_q)
        .unwrap_or(SessionMessageListOrder::Desc);
    let req = SessionMessageListRequest {
        session_id,
        limit,
        order,
        r#type,
        cursor: decoded.map(|d| d.0),
    };
    if wants_media_refs(&call.headers)
        && let Some(messages) = app
            .backend
            .session_message_list_media(&call.ctx, req.clone())
            .await?
    {
        let id_of = |m: &Value| {
            m.get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let previous = messages
            .first()
            .map(|m| encode_message_cursor(&id_of(m), order, CursorDirection::Previous));
        let next = messages
            .last()
            .map(|m| encode_message_cursor(&id_of(m), order, CursorDirection::Next));
        return Ok(respond::bare(&json!({
            "data": messages,
            "cursor": { "previous": previous, "next": next },
        })));
    }
    let messages = app.backend.session_message_list(&call.ctx, req).await?;
    let id_of = |m: &crate::generated::SessionMessageInfo| -> String {
        serde_json::to_value(m)
            .ok()
            .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    };
    let previous = messages
        .first()
        .map(|m| encode_message_cursor(&id_of(m), order, CursorDirection::Previous));
    let next = messages
        .last()
        .map(|m| encode_message_cursor(&id_of(m), order, CursorDirection::Next));
    Ok(respond::bare(&json!({
        "data": messages,
        "cursor": { "previous": previous, "next": next },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_paths_resolve_dot_segments_like_the_url_parser() {
        let p = "/api/experimental/artifacts/art_x/view";
        assert_eq!(
            whatwg_pathname(&format!("{p}/a/%2E%2E/index.html")),
            format!("{p}/index.html")
        );
        assert_eq!(
            whatwg_pathname(&format!("{p}/a/.%2e/b/%2e/c")),
            format!("{p}/b/c")
        );
        assert_eq!(whatwg_pathname(&format!("{p}/a/..")), format!("{p}/"));
        assert_eq!(whatwg_pathname(&format!("{p}/.")), format!("{p}/"));
        assert_eq!(whatwg_pathname(&format!("{p}/")), format!("{p}/"));
        assert_eq!(whatwg_pathname(p), p);
        assert_eq!(whatwg_pathname("/../../x"), "/x");
    }

    #[test]
    fn media_refs_capability_is_one_case_insensitive_token() {
        let headers = |v: &str| {
            let mut h = axum::http::HeaderMap::new();
            h.insert("x-opencode-capabilities", HeaderValue::from_str(v).unwrap());
            h
        };
        assert!(wants_media_refs(&headers("experimental-media-uri")));
        assert!(wants_media_refs(&headers("other, Experimental-Media-URI ")));
        assert!(!wants_media_refs(&headers("experimental-media-uris")));
        assert!(!wants_media_refs(&axum::http::HeaderMap::new()));
    }

    #[test]
    fn sessions_cursor_round_trip_and_key_order() {
        let q = SessionListQuery {
            order: Some(crate::generated::SessionListOrder::Asc),
            parent_id: Some(ParentFilter::Root),
            directory: Some("/d".into()),
            project: Some("p".into()),
            ..Default::default()
        };
        let c = encode_sessions_cursor(
            &q,
            SessionListAnchor {
                id: "ses_1".into(),
                time: 5,
                direction: CursorDirection::Next,
            },
        );
        let json = String::from_utf8(URL_SAFE_NO_PAD.decode(&c).unwrap()).unwrap();
        assert_eq!(
            json,
            r#"{"order":"asc","parentID":"null","directory":"/d","anchor":{"id":"ses_1","time":5,"direction":"next"}}"#
        );
        let back = decode_sessions_cursor(&c).unwrap();
        assert_eq!(back.parent_id, Some(ParentFilter::Root));
        assert_eq!(back.anchor.unwrap().time, 5);
        assert!(decode_sessions_cursor("!!").is_none());
        // a cursor without anchor is invalid
        let no_anchor = URL_SAFE_NO_PAD.encode(br#"{"order":"asc"}"#);
        assert!(decode_sessions_cursor(&no_anchor).is_none());
    }

    #[test]
    fn message_cursor_round_trip() {
        let c = encode_message_cursor(
            "msg_1",
            SessionMessageListOrder::Desc,
            CursorDirection::Previous,
        );
        assert_eq!(
            String::from_utf8(URL_SAFE_NO_PAD.decode(&c).unwrap()).unwrap(),
            r#"{"id":"msg_1","order":"desc","direction":"previous"}"#
        );
        let (cur, order) = decode_message_cursor(&c).unwrap();
        assert_eq!(cur.id, "msg_1");
        assert_eq!(order, SessionMessageListOrder::Desc);
        let bad = URL_SAFE_NO_PAD.encode(br#"{"id":"x","order":"desc","direction":"next"}"#);
        assert!(decode_message_cursor(&bad).is_none());
    }

    // ---- every `special` dispatch arm, driven over HTTP (tower oneshot) ----
    //
    // The exhaustive `match` in `special` forces an arm per special op; these tests drive each
    // arm through the real router so a mis-wired route, scope check, or handler body fails here.

    use std::sync::Arc;

    use axum::Router;
    use axum::http::{Request, StatusCode as HttpStatus};
    use futures::StreamExt as _;
    use tower::ServiceExt as _;

    use crate::backend::{
        ArtifactView, BlobFile, EventSubscription, FsFile, FsSource, MachineFile, MediaBlob,
        SessionLogStream,
    };
    use crate::generated::{
        ExperimentalBlobContentRequest, ExperimentalMachineFileReadRequest,
        ExperimentalMediaGetRequest, ExperimentalPersistentPtyGetRequest, LitUser, OPS, Op,
        PersistentPtyInfo, PersistentPtyInfoOutput, PersistentPtyInfoSize, Pty, PtyGetRequest,
        PtyStatus, SessionInfo, SessionInfoTime, SessionMessageInfo, SessionMessageUser,
        SessionMessageUserTime,
    };
    use crate::server::{ServerOptions, router};

    /// Every op routed to `special` (meta flag, plus the machine-link WebSocket the router
    /// sends here too). The coverage test below pins this list to the generated metas.
    const COVERED_SPECIALS: &[Op] = &[
        Op::ServerPair,
        Op::ServerConnect,
        Op::SessionList,
        Op::SessionMessageList,
        Op::ExperimentalSessionLog,
        Op::EventSubscribe,
        Op::ExperimentalMachineFileRead,
        Op::ExperimentalMediaGet,
        Op::ExperimentalBlobContent,
        Op::ExperimentalBrowserTunnel,
        Op::ExperimentalMachineLink,
        Op::ExperimentalArtifactsView,
        Op::ExperimentalSkillFile,
        Op::FsRead,
        Op::PtyConnectToken,
        Op::ExperimentalPersistentPtyConnectToken,
        Op::ExperimentalMcpClientToken,
        Op::ExperimentalMcpClient,
        Op::PtyConnect,
        Op::ExperimentalPersistentPtyConnect,
    ];

    #[test]
    fn special_coverage_table_matches_generated_metas() {
        let expected: std::collections::HashSet<String> = OPS
            .iter()
            .filter(|m| m.special || m.op == Op::ExperimentalMachineLink)
            .map(|m| format!("{:?}", m.op))
            .collect();
        let covered: std::collections::HashSet<String> = COVERED_SPECIALS
            .iter()
            .map(|op| format!("{op:?}"))
            .collect();
        assert_eq!(
            expected, covered,
            "the special-route test table drifted from OPS"
        );
    }

    struct FakeBackend {
        blob_path: std::path::PathBuf,
        events: tokio::sync::broadcast::Sender<Value>,
        artifact_view: std::sync::Mutex<ArtifactView>,
    }

    #[async_trait::async_trait]
    impl crate::backend::Backend for FakeBackend {
        async fn session_list(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::SessionListRequest,
        ) -> Result<Vec<SessionInfo>, ApiError> {
            Ok(vec![SessionInfo {
                id: "ses_fake1".into(),
                time: SessionInfoTime {
                    created: 1.0,
                    updated: 2.0,
                    ..Default::default()
                },
                ..Default::default()
            }])
        }

        async fn session_message_list(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::SessionMessageListRequest,
        ) -> Result<Vec<SessionMessageInfo>, ApiError> {
            Ok(vec![SessionMessageInfo::User(SessionMessageUser {
                id: "msg_fake1".into(),
                metadata: None,
                time: SessionMessageUserTime { created: 1.0 },
                text: "hello".into(),
                files: None,
                agents: None,
                skills: None,
                r#type: LitUser,
            })])
        }

        async fn experimental_session_log(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::generated::ExperimentalSessionLogRequest,
        ) -> Result<SessionLogStream, ApiError> {
            Ok(futures::stream::once(async {
                Ok(serde_json::json!({ "id": "msg_fake1", "text": "logged" }))
            })
            .boxed())
        }

        async fn event_subscribe(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::EventSubscribeRequest,
        ) -> Result<EventSubscription, ApiError> {
            Ok(EventSubscription::Broadcast(self.events.subscribe()))
        }

        async fn experimental_machine_file_read(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: ExperimentalMachineFileReadRequest,
        ) -> Result<MachineFile, ApiError> {
            Ok(MachineFile {
                name: "f.txt".into(),
                mime: "text/plain".into(),
                bytes: bytes::Bytes::from_static(b"machine-bytes"),
                mtime_ms: Some(1_760_000_000_000),
            })
        }

        async fn experimental_media_get(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: ExperimentalMediaGetRequest,
        ) -> Result<MediaBlob, ApiError> {
            Ok(MediaBlob {
                mime: "image/png".into(),
                data: bytes::Bytes::from_static(b"\x89PNG-fake"),
            })
        }

        async fn experimental_blob_content(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: ExperimentalBlobContentRequest,
        ) -> Result<BlobFile, ApiError> {
            Ok(BlobFile {
                path: self.blob_path.clone(),
                mime: "video/mp4".into(),
                bytes: 10,
            })
        }

        async fn experimental_browser_tunnel(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::BrowserTunnelRequest,
        ) -> Result<Box<dyn crate::backend::BrowserTunnelSession>, ApiError> {
            panic!("browser tunnel is only reached after a WebSocket upgrade")
        }

        async fn experimental_machine_link_ws(
            &self,
            _ctx: &crate::context::RequestContext,
        ) -> Result<Box<dyn crate::backend::MachineLinkSession>, ApiError> {
            panic!("machine link is only reached after a WebSocket upgrade")
        }

        async fn experimental_artifacts_view(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::ArtifactViewRequest,
        ) -> Result<ArtifactView, ApiError> {
            Ok(self.artifact_view.lock().unwrap().clone())
        }

        async fn experimental_skill_file(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::SkillFileRequest,
        ) -> Result<bytes::Bytes, ApiError> {
            Ok(bytes::Bytes::from_static(b"skill-bytes"))
        }

        async fn fs_read(
            &self,
            _ctx: &crate::context::RequestContext,
            _req: crate::backend::FsReadRequest,
        ) -> Result<FsFile, ApiError> {
            Ok(FsFile {
                size: 5,
                mtime_ms: Some(1_760_000_000_000),
                mime: "text/plain".into(),
                source: FsSource::Bytes(bytes::Bytes::from_static(b"hello")),
            })
        }

        async fn pty_get(
            &self,
            _ctx: &crate::context::RequestContext,
            req: PtyGetRequest,
        ) -> Result<Pty, ApiError> {
            Ok(Pty {
                id: req.pty_id,
                title: "fake".into(),
                command: "sh".into(),
                args: vec![],
                cwd: "/tmp".into(),
                status: PtyStatus::Running,
                pid: 42,
                exit_code: None,
            })
        }

        async fn experimental_persistent_pty_get(
            &self,
            _ctx: &crate::context::RequestContext,
            req: ExperimentalPersistentPtyGetRequest,
        ) -> Result<PersistentPtyInfo, ApiError> {
            Ok(PersistentPtyInfo {
                id: req.pty_id,
                title: "fake".into(),
                command: "sh".into(),
                args: vec![],
                cwd: "/tmp".into(),
                status: crate::generated::PersistentPtyInfoStatus::Running,
                pid: 42,
                exit_code: None,
                session_id: "ses_fake1".into(),
                user_title: None,
                foreground_process: None,
                size: PersistentPtyInfoSize::default(),
                output: PersistentPtyInfoOutput::default(),
            })
        }
    }

    fn fake_router() -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
        fake_router_inner(None)
    }

    fn fake_router_with_password(password: &str) -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
        fake_router_inner(Some(password.to_string()))
    }

    fn fake_router_inner(
        password: Option<String>,
    ) -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let blob_path = dir.path().join("blob-bytes");
        std::fs::write(&blob_path, b"0123456789").unwrap();
        let (events, _) = tokio::sync::broadcast::channel::<Value>(64);
        let fake = Arc::new(FakeBackend {
            blob_path,
            events,
            artifact_view: std::sync::Mutex::new(ArtifactView::File {
                mime: "text/html".into(),
                data: bytes::Bytes::from_static(b"<p>artifact</p>"),
            }),
        });
        let opts = ServerOptions {
            password,
            ready: true,
            ..Default::default()
        };
        let (router, _handle) =
            router(fake.clone() as Arc<dyn crate::backend::Backend>, &opts).unwrap();
        (router, fake, dir)
    }

    async fn call(
        router: &Router,
        method: &str,
        uri: &str,
        headers: &[(&'static str, &str)],
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let request = builder.body(axum::body::Body::empty()).unwrap();
        router.clone().oneshot(request).await.unwrap()
    }

    async fn body_string(res: Response) -> String {
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn body_json(res: Response) -> Value {
        serde_json::from_str(&body_string(res).await).unwrap()
    }

    fn header_str<'a>(res: &'a Response, name: &str) -> Option<&'a str> {
        res.headers().get(name).and_then(|v| v.to_str().ok())
    }

    /// Read SSE chunks until `needle` appears (chunks may coalesce or split arbitrarily).
    async fn read_until<E: std::fmt::Debug>(
        stream: &mut (impl futures::Stream<Item = Result<bytes::Bytes, E>> + Unpin),
        needle: &str,
    ) -> String {
        let mut buf = String::new();
        while !buf.contains(needle) {
            match tokio::time::timeout(std::time::Duration::from_secs(5), stream.next()).await {
                Ok(Some(Ok(chunk))) => buf.push_str(&String::from_utf8_lossy(&chunk)),
                other => panic!("stream ended before {needle:?}: {other:?} (have {buf:?})"),
            }
        }
        buf
    }

    #[tokio::test]
    async fn every_special_route_dispatches_through_the_router() {
        let (router, fake, _dir) = fake_router();

        // server.pair → server.connect (single-use): issue, redeem as JSON, replay must fail.
        // Pairing sessions are only minted when the server has a password (`Auth::issue_session`
        // is `None` without one), so this leg runs on a passworded router; everything else in
        // this test is credential-free.
        {
            use base64::Engine as _;
            let (pw_router, _pw_fake, _pw_dir) = fake_router_with_password("pw-test");
            let basic = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode("opencode:pw-test")
            );
            let res = call(
                &pw_router,
                "POST",
                "/api/pair",
                &[("authorization", &basic)],
            )
            .await;
            assert_eq!(res.status(), HttpStatus::OK);
            let pair = body_json(res).await;
            let code = pair["code"].as_str().unwrap().to_string();
            assert!(!code.is_empty());

            let res = call(
                &pw_router,
                "GET",
                &format!("/auth/connect/{code}"),
                &[("accept", "application/json")],
            )
            .await;
            assert_eq!(res.status(), HttpStatus::OK);
            let session = body_json(res).await;
            assert!(
                session["token"].as_str().is_some_and(|t| !t.is_empty()),
                "{session}"
            );

            let res = call(
                &pw_router,
                "GET",
                &format!("/auth/connect/{code}"),
                &[("accept", "application/json")],
            )
            .await;
            assert_eq!(
                res.status(),
                HttpStatus::UNAUTHORIZED,
                "codes are single-use"
            );
        }

        // session.list / session.message.list: data + cursor envelopes.
        let res = call(&router, "GET", "/api/session", &[]).await;
        assert_eq!(res.status(), HttpStatus::OK);
        let list = body_json(res).await;
        assert_eq!(list["data"][0]["id"], "ses_fake1");
        assert!(list["cursor"]["next"].is_string());

        let res = call(&router, "GET", "/api/session/ses_fake1/message", &[]).await;
        assert_eq!(res.status(), HttpStatus::OK);
        let messages = body_json(res).await;
        assert_eq!(messages["data"][0]["id"], "msg_fake1");
        assert_eq!(messages["data"][0]["text"], "hello");

        // experimental.session.log: SSE frames from the backend stream.
        let res = call(
            &router,
            "GET",
            "/api/experimental/session/ses_fake1/log",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(header_str(&res, "content-type"), Some("text/event-stream"));
        let mut stream = res.into_body().into_data_stream();
        let frame = read_until(&mut stream, "logged").await;
        assert!(frame.contains("msg_fake1"), "{frame}");

        // experimental.machine.file.read: backend bytes served as a sandboxed download.
        let res = call(
            &router,
            "GET",
            "/api/experimental/machine/file/read?path=alpha%3A%2Ftmp%2Ff.txt",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(body_string(res).await, "machine-bytes");

        // experimental.media.get: strong ETag + immutable cache; If-None-Match → 304.
        let hash = "a".repeat(64);
        let res = call(
            &router,
            "GET",
            &format!("/api/experimental/media/{hash}"),
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(
            header_str(&res, "etag"),
            Some(format!("\"{hash}\"").as_str())
        );
        let media_bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&media_bytes[..], b"\x89PNG-fake");

        let res = call(
            &router,
            "GET",
            &format!("/api/experimental/media/{hash}"),
            &[("if-none-match", &format!("\"{hash}\""))],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::NOT_MODIFIED);

        // experimental.blob.content: fsread serving over HTTP (range + 416 included).
        let blob_id = "blob_0123456789abcdefghijABCD12";
        let res = call(
            &router,
            "GET",
            &format!("/api/experimental/blob/{blob_id}/content"),
            &[("range", "bytes=2-5")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::PARTIAL_CONTENT);
        assert_eq!(header_str(&res, "content-range"), Some("bytes 2-5/10"));
        assert_eq!(body_string(res).await, "2345");

        let res = call(
            &router,
            "GET",
            &format!("/api/experimental/blob/{blob_id}/content"),
            &[("range", "bytes=50-60")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_str(&res, "content-range"), Some("bytes */10"));

        // experimental.browser.tunnel: a plain HTTP request (no WebSocket upgrade)
        // is rejected with a bare 400 before ticket handling, matching upstream's
        // ws dispatch; the ticket gate below only applies to real upgrades.
        let res = call(&router, "GET", "/api/experimental/browser/tunnel", &[]).await;
        assert_eq!(res.status(), HttpStatus::BAD_REQUEST);

        // experimental.machine.link: without a WebSocket upgrade there is no link.
        let res = call(&router, "GET", "/api/experimental/machine/link", &[]).await;
        assert_eq!(res.status(), HttpStatus::NOT_FOUND);

        // experimental.artifacts.view: file arm, then the redirect arm for the bare path.
        let res = call(
            &router,
            "GET",
            "/api/experimental/artifacts/art_fake1/view/index.html",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(
            header_str(&res, "content-security-policy"),
            Some("sandbox allow-scripts")
        );
        assert_eq!(body_string(res).await, "<p>artifact</p>");

        *fake.artifact_view.lock().unwrap() =
            ArtifactView::Redirect("/api/experimental/artifacts/art_fake1/view/".into());
        let res = call(
            &router,
            "GET",
            "/api/experimental/artifacts/art_fake1/view?x=1",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::PERMANENT_REDIRECT);
        assert_eq!(
            header_str(&res, "location"),
            Some("/api/experimental/artifacts/art_fake1/view/")
        );

        // experimental.skill.file: octet-stream download of the skill's bytes.
        let res = call(
            &router,
            "GET",
            "/api/experimental/skill/skill1/file/data.txt",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(
            header_str(&res, "content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(body_string(res).await, "skill-bytes");

        // fs.read: the fake file through `serve` (validators + body).
        let res = call(&router, "GET", "/api/fs/read/tmp/note.txt", &[]).await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert!(header_str(&res, "etag").is_some());
        assert_eq!(body_string(res).await, "hello");

        // pty.connect.token / persistent: the ticket header gates minting (403 without it).
        let res = call(&router, "POST", "/api/pty/pty_fake/connect-token", &[]).await;
        assert_eq!(res.status(), HttpStatus::FORBIDDEN);

        let res = call(
            &router,
            "POST",
            "/api/pty/pty_fake/connect-token",
            &[("x-opencode-ticket", "1")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        let token = body_json(res).await;
        // Envelope::Location: `{location, data: {ticket, expires_in}}`.
        assert!(
            token["data"]["ticket"]
                .as_str()
                .is_some_and(|t| !t.is_empty()),
            "{token}"
        );

        let res = call(
            &router,
            "POST",
            "/api/experimental/persistent-pty/pty_fake/connect-token",
            &[("x-opencode-ticket", "1")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);
        let token = body_json(res).await;
        assert!(
            token["data"]["ticket"]
                .as_str()
                .is_some_and(|t| !t.is_empty()),
            "{token}"
        );

        // experimental.mcp.client.token: name + ticket header.
        let res = call(
            &router,
            "POST",
            "/api/experimental/client-mcp/token?name=mine",
            &[("x-opencode-ticket", "1")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::OK);

        let res = call(
            &router,
            "POST",
            "/api/experimental/client-mcp/token",
            &[("x-opencode-ticket", "1")],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::BAD_REQUEST, "name is required");

        // WebSocket ops without an upgrade: all answer a bare 400 (upstream ws
        // dispatch rejects non-upgrades before ticket/origin handling).
        let res = call(
            &router,
            "GET",
            "/api/experimental/client-mcp?name=mine",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::BAD_REQUEST);

        let res = call(&router, "GET", "/api/pty/pty_fake/connect", &[]).await;
        assert_eq!(res.status(), HttpStatus::BAD_REQUEST);

        let res = call(
            &router,
            "GET",
            "/api/experimental/persistent-pty/pty_fake/connect",
            &[],
        )
        .await;
        assert_eq!(res.status(), HttpStatus::BAD_REQUEST);
    }

    /// `event.subscribe` over a live `/api/event`: `server.connected` arrives first carrying the
    /// stream's random ID, then broadcasts reach the same connection.
    #[tokio::test]
    async fn event_stream_carries_stream_id_then_broadcast_events() {
        let (router, fake, _dir) = fake_router();
        let res = call(&router, "GET", "/api/event", &[]).await;
        assert_eq!(res.status(), HttpStatus::OK);
        assert_eq!(header_str(&res, "content-type"), Some("text/event-stream"));

        let mut stream = res.into_body().into_data_stream();
        let first = read_until(&mut stream, "server.connected").await;
        let data_line = first
            .lines()
            .find(|l| l.starts_with("data: "))
            .expect("a data frame");
        let event: Value = serde_json::from_str(data_line.trim_start_matches("data: ")).unwrap();
        let stream_id = event["data"]["stream"].as_str().unwrap().to_string();
        assert!(!stream_id.is_empty(), "{event}");

        fake.events
            .send(serde_json::json!({ "id": "evt_1", "type": "session.idle", "data": {} }))
            .unwrap();
        let second = read_until(&mut stream, "session.idle").await;
        assert!(second.contains("evt_1"), "{second}");
    }
}
