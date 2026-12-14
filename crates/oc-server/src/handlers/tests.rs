//! Unit tests for the special-cased handlers: cursors, media, tickets and session listing.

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
impl crate::generated::SessionBackend for FakeBackend {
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
}

#[async_trait::async_trait]
impl crate::generated::ExperimentalBackend for FakeBackend {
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
}

#[async_trait::async_trait]
impl crate::generated::TerminalBackend for FakeBackend {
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

#[async_trait::async_trait]
impl crate::generated::IntegrationBackend for FakeBackend {}

#[async_trait::async_trait]
impl crate::generated::WorkspaceBackend for FakeBackend {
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
}

#[async_trait::async_trait]
impl crate::generated::SystemBackend for FakeBackend {
    async fn event_subscribe(
        &self,
        _ctx: &crate::context::RequestContext,
        _req: crate::backend::EventSubscribeRequest,
    ) -> Result<EventSubscription, ApiError> {
        Ok(EventSubscription::Broadcast(self.events.subscribe()))
    }
}

fn fake_router() -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
    fake_router_inner(None)
}

fn fake_router_with_password(password: &str) -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
    fake_router_inner(Some(password.to_string()))
}

fn fake_router_inner(password: Option<String>) -> (Router, Arc<FakeBackend>, tempfile::TempDir) {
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
