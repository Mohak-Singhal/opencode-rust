use super::*;
use crate::host::{HostKey, HostProperty};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn fetch_turns_bun_file_body_into_bytes_and_preserves_its_mime_type() {
    let file_bytes = crate::host::host_fn("BunFile.bytes", 0, |_| {
        HostCall::Ready(Ok(HostValue::Bytes(b"file-body".to_vec())))
    });
    let mut args = vec![
        HostValue::String("https://example.test/upload".into()),
        HostValue::Object(vec![(
            "body".into(),
            HostValue::Object(vec![
                (
                    "type".into(),
                    HostValue::String("text/plain;charset=utf-8".into()),
                ),
                ("bytes".into(), file_bytes),
            ]),
        )]),
    ];
    prepare_bun_file_body(&mut args).await.unwrap();
    let request = build_request(&args).unwrap();
    assert_eq!(request.body.as_deref(), Some(&b"file-body"[..]));
    assert!(request.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type") && value == "text/plain;charset=utf-8"
    }));
}

/// A server answering the given hops in order: `(status, location)`, the body always `ok`.
async fn server(hops: Vec<(u16, Option<&'static str>)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for (status, location) in hops {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let mut head =
                format!("HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n");
            if let Some(location) = location {
                head.push_str(&format!("location: {location}\r\n"));
            }
            head.push_str("\r\nok");
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.flush().await;
        }
    });
    format!("http://{addr}")
}

fn fetch() -> Fetch {
    Fetch {
        client: Arc::new(crate::web::ReqwestClient::manual()),
        authorize: None,
        check_redirect: None,
        api_refusal: None,
        opencode_authorize: None,
        opencode_fetch: None,
    }
}

fn property(value: &HostValue, name: &str) -> HostValue {
    match value {
        HostValue::Live(entries) => entries
            .iter()
            .find(|(key, _)| matches!(key, HostKey::String(k) if k == name))
            .map(|(_, property)| match property {
                HostProperty::Value(v) => v.clone(),
                HostProperty::Getter(get) => get(),
            })
            .unwrap_or(HostValue::Undefined),
        other => panic!("expected a live response, got {other:?}"),
    }
}

fn number(value: &HostValue, name: &str) -> f64 {
    match property(value, name) {
        HostValue::Number(n) => n,
        other => panic!("{name} is {other:?}, not a number"),
    }
}

fn boolean(value: &HostValue, name: &str) -> bool {
    match property(value, name) {
        HostValue::Bool(b) => b,
        other => panic!("{name} is {other:?}, not a boolean"),
    }
}

fn text(value: &HostValue, name: &str) -> String {
    match property(value, name) {
        HostValue::String(s) => s,
        other => panic!("{name} is {other:?}, not a string"),
    }
}

async fn call(url: String, init: Option<HostValue>) -> Result<HostValue, HostValue> {
    let mut args = vec![HostValue::String(url)];
    if let Some(init) = init {
        args.push(init);
    }
    match fetch().call(args) {
        HostCall::Pending(future) | HostCall::Block(future) => future.await,
        HostCall::Ready(value) => value,
    }
}

/// 2.5.1 #69042: without a `redirect` init the chain is followed, and the hop count is reported.
#[tokio::test]
async fn fetch_follows_redirects_by_default() {
    let url = server(vec![(302, Some("/next")), (200, None)]).await;
    let response = call(format!("{url}/start"), None).await.unwrap();
    assert_eq!(number(&response, "status"), 200.0);
    assert!(boolean(&response, "redirected"));
    assert_eq!(text(&response, "url"), format!("{url}/next"));
}

/// `redirect: "manual"` returns the redirect response itself, as Bun's and Node's fetch do.
#[tokio::test]
async fn fetch_returns_the_redirect_response_when_manual() {
    let url = server(vec![(302, Some("/next"))]).await;
    let init = HostValue::Object(vec![(
        "redirect".into(),
        HostValue::String("manual".into()),
    )]);
    let response = call(format!("{url}/start"), Some(init)).await.unwrap();
    assert_eq!(number(&response, "status"), 302.0);
    assert!(!boolean(&response, "redirected"));
    assert!(matches!(
        property(&response, "headers"),
        HostValue::Headers(headers)
            if headers.iter().any(|(k, v)| k == "location" && v == "/next")
    ));
}

/// `redirect: "error"` fails with a `TypeError` instead of following the redirect.
#[tokio::test]
async fn fetch_fails_on_a_redirect_when_error() {
    let url = server(vec![(302, Some("/next"))]).await;
    let init = HostValue::Object(vec![("redirect".into(), HostValue::String("error".into()))]);
    let error = call(format!("{url}/start"), Some(init)).await.unwrap_err();
    assert!(
        format!("{error:?}").contains("redirect: \"error\""),
        "unexpected error: {error:?}"
    );
}

#[test]
fn redirect_mode_defaults_to_follow() {
    assert_eq!(
        redirect_mode(&[HostValue::String("u".into())]),
        RedirectMode::Follow
    );
    for (given, expected) in [
        ("follow", RedirectMode::Follow),
        ("manual", RedirectMode::Manual),
        ("error", RedirectMode::Error),
        ("other", RedirectMode::Follow),
    ] {
        let args = vec![
            HostValue::String("u".into()),
            HostValue::Object(vec![("redirect".into(), HostValue::String(given.into()))]),
        ];
        assert_eq!(redirect_mode(&args), expected, "{given}");
    }
}
