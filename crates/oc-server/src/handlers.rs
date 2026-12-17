//! Hand-written handlers for operations the generic dispatcher does not cover.

use axum::extract::ws::WebSocketUpgrade;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
#[cfg(test)]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use crate::app::App;
use crate::auth::{PAIRING_TTL_SECONDS, TICKET_TTL_SECONDS, TicketScope};
use crate::backend::{
    CursorDirection, EventSubscribeRequest, FsReadRequest, SessionMessageListRequest,
};
use crate::cors::is_allowed_request_origin;
use crate::error::ApiError;
use crate::generated::{
    ExperimentalMediaGetRequest, ExperimentalPersistentPtyGetRequest,
    ExperimentalSessionLogRequest, Op, OpMeta, PairingCode, PtyGetRequest, PtyTicketConnectToken,
    SessionMessageListOrder,
};
use crate::location::decode_uri_component;
use crate::router::{Call, respond};

mod cursors;
mod media;

#[cfg(test)]
use crate::backend::{ParentFilter, SessionListAnchor, SessionListQuery};
use cursors::{decode_message_cursor, encode_message_cursor, session_list, whatwg_pathname};
#[cfg(test)]
pub(crate) use cursors::{decode_sessions_cursor, encode_sessions_cursor};
pub(crate) use media::check_ticket_request;
use media::{BLOB_ID_PATTERN, media_response, server_connect};
pub(crate) async fn special(
    app: &App,
    meta: &'static OpMeta,
    call: Call,
    uri: Uri,
    ws: Option<WebSocketUpgrade>,
) -> Result<Response, ApiError> {
    match meta.op {
        Op::ServerPair => {
            crate::remote_access::check(app).await?;
            let code = app.pairing.issue();
            Ok(respond::bare(&PairingCode {
                code,
                expires_in: PAIRING_TTL_SECONDS,
            }))
        }
        Op::ServerConnect => {
            crate::remote_access::check(app).await?;
            server_connect(app, &call)
        }
        Op::SessionList => session_list(app, &call).await,
        Op::SessionMessageList => session_message_list(app, &call).await,
        Op::ExperimentalSessionLog => experimental_session_log(app, &call).await,

        Op::EventSubscribe => event_subscribe(app, &call).await,

        Op::ExperimentalMachineFileRead => machine_file_read(app, &call).await,

        Op::ExperimentalMediaGet => media_get(app, &call).await,

        Op::ExperimentalBlobContent => blob_content(app, &call).await,

        Op::ExperimentalBrowserTunnel => browser_tunnel(app, &call, uri, ws).await,
        Op::ExperimentalMachineLink => machine_link(app, &call, ws).await,
        Op::ExperimentalArtifactsView => artifacts_view(app, &call, &uri).await,

        Op::ExperimentalSkillFile => skill_file(app, &call, &uri).await,
        Op::ExperimentalGenerateSpeech => generate_speech(app, call).await,

        Op::FsRead => fs_read(app, &call, &uri).await,

        Op::PtyConnectToken => pty_connect_token(app, &call).await,

        Op::ExperimentalPersistentPtyConnectToken => persistent_pty_connect_token(app, &call).await,

        Op::ExperimentalMcpClientToken => crate::mcp_client::token(app, &call),
        Op::ExperimentalMcpClient => crate::mcp_client::connect(app, call, ws).await,
        Op::PtyConnect => crate::pty::connect(app, call, ws).await,
        Op::ExperimentalPersistentPtyConnect => crate::pty::persistent_connect(app, call, ws).await,
        other => Err(ApiError::defect(format!(
            "no special handler for {other:?}"
        ))),
    }
}

async fn experimental_session_log(app: &App, call: &Call) -> Result<Response, ApiError> {
    let req = ExperimentalSessionLogRequest {
        session_id: call.path_str("sessionID", Some("^ses"))?,
        after: call.query_int("after", Some(0), None)?,
        follow: call.query_bool("follow")?,
    };
    let stream = app.backend.experimental_session_log(&call.ctx, req).await?;
    Ok(crate::sse::session_log_response(stream))
}

async fn event_subscribe(app: &App, call: &Call) -> Result<Response, ApiError> {
    let types = event_types(call)?;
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
            None => tracing::debug!("the backend holds no space store: the stream has no spaces"),
        }
    });
    Ok(crate::sse::event_response_with_open(sub, types, open))
}

async fn machine_file_read(app: &App, call: &Call) -> Result<Response, ApiError> {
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

async fn media_get(app: &App, call: &Call) -> Result<Response, ApiError> {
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

async fn blob_content(app: &App, call: &Call) -> Result<Response, ApiError> {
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

async fn artifacts_view(app: &App, call: &Call, uri: &Uri) -> Result<Response, ApiError> {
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

async fn skill_file(app: &App, call: &Call, uri: &Uri) -> Result<Response, ApiError> {
    let skill_id = call.path_str("skillID", None)?;
    let raw_path = uri
        .path()
        .split("/api/experimental/skill/")
        .nth(1)
        .and_then(|tail| tail.split_once("/file/").map(|(_, path)| path))
        .unwrap_or("");
    let path = decode_uri_component(raw_path).ok_or_else(|| ApiError::file_not_found(raw_path))?;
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

async fn generate_speech(app: &App, call: Call) -> Result<Response, ApiError> {
    let body: crate::generated::GenerateSpeechRequest =
        call.json_body_for("experimental.generate.speech")?;
    let content_type = match body.format.as_deref().unwrap_or("mp3") {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "pcm" => "audio/pcm",
        "opus" => "audio/ogg",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    };
    let req = crate::generated::ExperimentalGenerateSpeechRequest { body };
    let out = app
        .backend
        .experimental_generate_speech(&call.ctx, req)
        .await?;
    let mut res = (StatusCode::OK, out).into_response();
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

async fn fs_read(app: &App, call: &Call, uri: &Uri) -> Result<Response, ApiError> {
    let raw = uri
        .path()
        .get("/api/fs/read/".len()..)
        .unwrap_or("")
        .to_string();
    let path = decode_uri_component(&raw).ok_or_else(|| ApiError::file_not_found(raw.clone()))?;
    let file = app
        .backend
        .fs_read(&call.ctx, FsReadRequest { path: path.clone() })
        .await?;
    Ok(crate::fsread::serve(&call.method, &call.headers, file, &path).await)
}

async fn pty_connect_token(app: &App, call: &Call) -> Result<Response, ApiError> {
    let pty_id = call.path_str("ptyID", Some("^pty"))?;
    check_ticket_request(app, call, "Invalid PTY connect token request")?;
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

async fn persistent_pty_connect_token(app: &App, call: &Call) -> Result<Response, ApiError> {
    let pty_id = call.path_str("ptyID", Some("^pty"))?;
    check_ticket_request(app, call, "Invalid persistent PTY connect token request")?;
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
mod tests;
