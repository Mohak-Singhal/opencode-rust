use super::*;
use futures::TryStreamExt as _;

#[derive(Default)]
struct NoopBackend;

#[async_trait::async_trait]
impl crate::generated::ExperimentalBackend for NoopBackend {
    async fn experimental_machine_link_ws(
        &self,
        _ctx: &crate::context::RequestContext,
    ) -> Result<Box<dyn crate::backend::MachineLinkSession>, crate::error::ApiError> {
        panic!("machine-link WebSocket is not used by NoopBackend tests")
    }
}

#[async_trait::async_trait]
impl crate::generated::SessionBackend for NoopBackend {}

#[async_trait::async_trait]
impl crate::generated::TerminalBackend for NoopBackend {}

#[async_trait::async_trait]
impl crate::generated::IntegrationBackend for NoopBackend {}

#[async_trait::async_trait]
impl crate::generated::WorkspaceBackend for NoopBackend {}

#[async_trait::async_trait]
impl crate::generated::SystemBackend for NoopBackend {}

#[test]
fn unauthenticated_binding_requires_literal_loopback_ip() {
    assert!(validate_auth_binding("127.0.0.1", None).is_ok());
    assert!(validate_auth_binding("::1", None).is_ok());
    assert!(validate_auth_binding("[::1]", Some("secret")).is_ok());
    assert!(validate_auth_binding("0.0.0.0", None).is_err());
    assert!(validate_auth_binding("::", None).is_err());
    assert!(validate_auth_binding("localhost", None).is_err());
    assert!(validate_auth_binding("192.168.1.10", Some("secret")).is_ok());
    assert!(validate_auth_binding("0.0.0.0", Some("secret")).is_ok());
    assert!(validate_auth_binding("127.0.0.1", Some("")).is_ok());
}

#[test]
fn router_rejects_unauthenticated_non_loopback_binding() {
    let options = ServerOptions {
        hostname: "0.0.0.0".into(),
        ..ServerOptions::default()
    };
    assert!(router(Arc::new(NoopBackend), &options).is_err());
}

#[tokio::test]
async fn serve_rejects_unauthenticated_non_loopback_before_binding() {
    let options = ServerOptions {
        hostname: "0.0.0.0".into(),
        ..ServerOptions::default()
    };
    assert!(serve(Arc::new(NoopBackend), options).await.is_err());
}

#[test]
fn urls() {
    assert_eq!(
        connection_urls("127.0.0.1", 4096),
        vec!["http://127.0.0.1:4096"]
    );
    assert_eq!(connection_urls("0.0.0.0", 1), vec!["http://127.0.0.1:1"]);
    assert_eq!(connection_urls("::1", 2), vec!["http://[::1]:2"]);
    assert_eq!(connection_urls("::", 3), vec!["http://[::1]:3"]);
}

#[test]
fn compressible_types() {
    assert!(compressible("application/json"));
    assert!(compressible("text/html; charset=utf-8"));
    assert!(compressible("application/problem+json"));
    assert!(!compressible("text/event-stream"));
    assert!(!compressible("image/png"));
    assert!(!compressible("application/octet-stream"));
}

#[tokio::test]
async fn code_mode_api_uses_the_local_router_credentials_and_location() {
    let directory = tempfile::tempdir().unwrap();
    let options = ServerOptions {
        password: Some("inside-secret".into()),
        cwd: Some(directory.path().to_string_lossy().into_owned()),
        ready: true,
        ..ServerOptions::default()
    };
    let (_, handle) = router(Arc::new(NoopBackend), &options).unwrap();
    let response = (handle._code_mode_api)(oc_tools::host::CodeModeApiRequest {
        method: "GET".into(),
        url: "http://opencode.local/api/info".into(),
        directory: directory.path().to_string_lossy().into_owned(),
        headers: Vec::new(),
        body: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(response.status, 200);
    let response_body = response.body.try_concat().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&response_body).unwrap();
    assert_eq!(body["version"], options.version);
}

#[tokio::test]
async fn code_mode_api_passes_the_selected_location_to_the_local_router() {
    let app = Router::new().route(
        "/api/probe",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            axum::Json(serde_json::json!({
                "directory": headers.get(crate::location::DIRECTORY_HEADER).and_then(|value| value.to_str().ok()),
                "authorization": headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()),
            }))
        }),
    );
    let api = code_mode_api(app, Some("inside-secret".into()));
    let response = api(oc_tools::host::CodeModeApiRequest {
        method: "GET".into(),
        url: "http://opencode.local/api/probe".into(),
        directory: "/tmp/project with spaces".into(),
        headers: Vec::new(),
        body: Vec::new(),
    })
    .await
    .unwrap();
    let response_body = response.body.try_concat().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&response_body).unwrap();
    assert_eq!(body["directory"], "%2Ftmp%2Fproject%20with%20spaces");
    assert_eq!(
        body["authorization"],
        "Basic b3BlbmNvZGU6aW5zaWRlLXNlY3JldA=="
    );
}

#[tokio::test]
async fn code_mode_api_returns_before_a_live_event_stream_finishes() {
    use futures::StreamExt as _;

    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let receiver = Arc::new(std::sync::Mutex::new(Some(receiver)));
    let route_receiver = receiver.clone();
    let app = Router::new().route(
        "/api/events",
        axum::routing::get(move || {
            let receiver = route_receiver.lock().unwrap().take().unwrap();
            async move {
                let body = futures::stream::unfold(receiver, |mut receiver| async move {
                    receiver.recv().await.map(|chunk| {
                        (
                            Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)),
                            receiver,
                        )
                    })
                });
                Body::from_stream(body)
            }
        }),
    );
    let api = code_mode_api(app, None);
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        api(oc_tools::host::CodeModeApiRequest {
            method: "GET".into(),
            url: "http://opencode.local/api/events".into(),
            directory: "/tmp".into(),
            headers: Vec::new(),
            body: Vec::new(),
        }),
    )
    .await
    .expect("response headers should not wait for the body stream to finish")
    .unwrap();

    let mut body = response.body;
    sender.send(b"data: first\n\n".to_vec()).unwrap();
    assert_eq!(body.next().await.unwrap().unwrap(), b"data: first\n\n");
    sender.send(b"data: second\n\n".to_vec()).unwrap();
    assert_eq!(body.next().await.unwrap().unwrap(), b"data: second\n\n");
    drop(sender);
    assert!(body.next().await.is_none());
}
