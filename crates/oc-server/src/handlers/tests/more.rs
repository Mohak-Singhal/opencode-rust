//! Additional handler tests (extracted from `handlers/tests.rs`).

use super::*;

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
