//! Unit tests for the special-cased handlers: cursors, media, tickets and session listing.

use super::*;

mod more;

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
    Op::ExperimentalGenerateSpeech,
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
