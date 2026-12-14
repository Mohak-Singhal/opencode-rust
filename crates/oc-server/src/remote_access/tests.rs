//! `server/test/remote-access.test.ts` (v2.4.6, #68919), with a backend that reports the policy.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request, StatusCode};
use base64::Engine;
use serde_json::Value;
use tower::ServiceExt;

use crate::auth::{Auth, session_cookie_name};
use crate::backend::{ApiError, MachineLinkSession, RequestContext};
use crate::server::{ServerOptions, router};

const MESSAGE: &str = "Blocked by configuration policy: remote access is turned off";

struct PolicyBackend {
    denied: Option<String>,
}

#[async_trait::async_trait]
impl crate::generated::SessionBackend for PolicyBackend {}

#[async_trait::async_trait]
impl crate::generated::ExperimentalBackend for PolicyBackend {
    async fn experimental_machine_link_ws(
        &self,
        _ctx: &RequestContext,
    ) -> Result<Box<dyn MachineLinkSession>, ApiError> {
        panic!("not used")
    }
}

#[async_trait::async_trait]
impl crate::generated::TerminalBackend for PolicyBackend {}

#[async_trait::async_trait]
impl crate::generated::IntegrationBackend for PolicyBackend {}

#[async_trait::async_trait]
impl crate::generated::WorkspaceBackend for PolicyBackend {}

#[async_trait::async_trait]
impl crate::generated::SystemBackend for PolicyBackend {
    async fn remote_access_denied(&self) -> Result<Option<String>, ApiError> {
        Ok(self.denied.clone())
    }
}

fn routes(denied: Option<&str>) -> (Router, crate::server::RouterHandle) {
    let backend = Arc::new(PolicyBackend {
        denied: denied.map(String::from),
    });
    let opts = ServerOptions {
        password: Some("secret".into()),
        ready: true,
        ..Default::default()
    };
    router(backend, &opts).unwrap()
}

fn basic(password: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"));
    format!("Basic {encoded}")
}

#[derive(Default)]
struct Call<'a> {
    method: &'a str,
    authorization: Option<String>,
    cookie: Option<String>,
    peer: Option<&'a str>,
}

async fn request(router: &Router, path: &str, call: Call<'_>) -> (StatusCode, Value) {
    let method = if call.method.is_empty() {
        "GET"
    } else {
        call.method
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:4096");
    if let Some(value) = &call.authorization {
        builder = builder.header("authorization", value);
    }
    if let Some(value) = &call.cookie {
        builder = builder.header("cookie", value);
    }
    let mut req = builder.body(Body::empty()).unwrap();
    let peer: SocketAddr = call.peer.unwrap_or("127.0.0.1:50000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn forbidden(result: &(StatusCode, Value)) {
    assert_eq!(result.0, StatusCode::FORBIDDEN, "{result:?}");
    assert_eq!(result.1["_tag"], "ForbiddenError");
    assert_eq!(result.1["message"], MESSAGE);
}

#[tokio::test]
async fn deny_refuses_pairing_paired_devices_and_other_machines() {
    let (router, _handle) = routes(Some(MESSAGE));
    let token = Auth::new(Some("secret".into())).issue_session().unwrap();
    let cookie = format!("{}={token}", session_cookie_name(Some("127.0.0.1:4096")));
    let password = || Some(basic("secret"));

    let pair = Call {
        method: "POST",
        authorization: password(),
        ..Default::default()
    };
    forbidden(&request(&router, "/api/pair", pair).await);
    forbidden(&request(&router, "/auth/connect/code", Call::default()).await);
    let session = Call {
        authorization: Some(basic(&token)),
        ..Default::default()
    };
    forbidden(&request(&router, "/api/info", session).await);
    let with_cookie = Call {
        cookie: Some(cookie.clone()),
        ..Default::default()
    };
    forbidden(&request(&router, "/api/info", with_cookie).await);
    let other_machine = Call {
        authorization: password(),
        peer: Some("192.168.1.20:5000"),
        ..Default::default()
    };
    forbidden(&request(&router, "/api/info", other_machine).await);

    // Clients on the same machine sign in with the password.
    let local = Call {
        authorization: password(),
        ..Default::default()
    };
    assert_ne!(
        request(&router, "/api/info", local).await.0,
        StatusCode::FORBIDDEN
    );
    let mapped = Call {
        authorization: password(),
        peer: Some("[::ffff:127.0.0.1]:5000"),
        ..Default::default()
    };
    assert_ne!(
        request(&router, "/api/info", mapped).await.0,
        StatusCode::FORBIDDEN
    );
    // The password wins over a pairing cookie left in the same browser.
    let both = Call {
        authorization: password(),
        cookie: Some(cookie),
        ..Default::default()
    };
    assert_ne!(
        request(&router, "/api/info", both).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn remote_access_works_without_the_policy() {
    let (router, _handle) = routes(None);
    let token = Auth::new(Some("secret".into())).issue_session().unwrap();
    let pair = Call {
        method: "POST",
        authorization: Some(basic("secret")),
        ..Default::default()
    };
    assert_eq!(request(&router, "/api/pair", pair).await.0, StatusCode::OK);
    let session = Call {
        authorization: Some(basic(&token)),
        ..Default::default()
    };
    assert_ne!(
        request(&router, "/api/info", session).await.0,
        StatusCode::FORBIDDEN
    );
    let other = Call {
        authorization: Some(basic("secret")),
        peer: Some("192.168.1.20:5000"),
        ..Default::default()
    };
    assert_ne!(
        request(&router, "/api/info", other).await.0,
        StatusCode::FORBIDDEN
    );
}
