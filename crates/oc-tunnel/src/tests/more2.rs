use super::*;

#[tokio::test]
async fn unusable_proxies_stop_the_tunnel() {
    let relay = FakeRelay::start(Options::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let target = target().await;

    // Without a tunnel yet, creating it fails as a network error, which is retried by the caller.
    let socks = client_with(
        &relay,
        storage.clone(),
        &[("HTTP_PROXY", "socks5://127.0.0.1:1")],
    );
    let error = socks
        .connect("default", routes(&target), None)
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        format!(
            "Failed to create tunnel: Transport error (POST {}api/tunnel)",
            relay.api
        )
    );
    assert!(!error.is_fatal());
    assert!(relay.log().is_empty());
    test_client(&relay, storage.clone())
        .connect("default", routes(&target), None)
        .await
        .unwrap()
        .close()
        .await;

    // With a tunnel whose certificate has not expired, an unreachable API is skipped and the bridge refuses the
    // proxy for good.
    let cases = [
        (
            ("HTTP_PROXY", "socks5://127.0.0.1:1"),
            "HTTP_PROXY uses an unsupported proxy scheme 'socks5': OpenTunnel connects through http:// and https:// proxies",
        ),
        (
            ("http_proxy", "http://[bad"),
            "http_proxy is not a valid proxy URL",
        ),
        (
            ("ALL_PROXY", "socks://127.0.0.1:1"),
            "ALL_PROXY uses an unsupported proxy scheme 'socks': OpenTunnel connects through http:// and https:// proxies",
        ),
    ];
    for ((name, value), message) in cases {
        let proxied = client_with(&relay, storage.clone(), &[(name, value)]);
        let (events, sink) = recorder();
        let error = proxied
            .connect("default", routes(&target), Some(sink))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            format!("Failed to connect tunnel: {message}")
        );
        assert!(error.is_fatal(), "{error}");
        assert_eq!(error.code(), None);
        let events = events.lock().clone();
        assert_eq!(
            events,
            vec![
                Event::Connecting { attempt: 0 },
                Event::Stopped {
                    error: Some(message.into())
                }
            ]
        );
    }
    // `HTTPS_PROXY` is only for https and wss URLs.
    let https_only = client_with(&relay, storage, &[("HTTPS_PROXY", "socks5://127.0.0.1:1")]);
    https_only
        .connect("default", routes(&target), None)
        .await
        .unwrap()
        .close()
        .await;
}

#[tokio::test]
async fn api_failures_are_retried_and_described() {
    let relay = FakeRelay::start(Options::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let client = test_client(&relay, storage.clone());
    let progress = Arc::new(Mutex::new(Vec::new()));
    let seen = progress.clone();
    let on = move |p: crate::Progress| seen.lock().push(p);
    client
        .ensure_with_progress("default", Some(&on))
        .await
        .unwrap();
    progress.lock().clear();
    client
        .ensure_with_progress("default", Some(&on))
        .await
        .unwrap();
    assert_eq!(
        *progress.lock(),
        vec![crate::Progress::CheckingCertificate, crate::Progress::Ready]
    );

    // Reads are retried on 5xx; once they still fail, a certificate that has not expired keeps serving.
    relay.clear_log();
    relay.options(|o| o.certificate_error = Some((500, "Whatever".into())));
    client.ensure("default").await.unwrap();
    assert_eq!(
        relay
            .log()
            .iter()
            .filter(|e| e["http"] == "GET /api/tunnel/:id/certificate")
            .count(),
        7
    );

    // An error the API answers with is neither retried nor skipped.
    relay.clear_log();
    relay.options(|o| o.certificate_error = Some((404, "TunnelNotFoundError".into())));
    let error = client.ensure("default").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Failed to read certificate: TunnelNotFoundError: Fake failure"
    );
    assert_eq!(
        relay
            .log()
            .iter()
            .filter(|e| e["http"] == "GET /api/tunnel/:id/certificate")
            .count(),
        1
    );
    // A status the endpoint does not declare is described by its status.
    relay.options(|o| o.certificate_error = Some((409, "Nope".into())));
    assert_eq!(
        client.ensure("default").await.unwrap_err().to_string(),
        "Failed to read certificate: HTTP 409"
    );

    // Invalid routes are reported as the SDK does, with the message twice.
    let error = client
        .connect(
            "default",
            crate::routes::routes([("Bad_Name", "127.0.0.1:1")]),
            None,
        )
        .await;
    assert_eq!(
        error.err().unwrap().to_string(),
        "Invalid route name 'Bad_Name': Invalid route name 'Bad_Name'"
    );
}

#[tokio::test]
async fn route_conflicts_and_proxy_protocol_routes() {
    let relay = FakeRelay::start(Options::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let target = target().await;

    // A PROXY protocol header reaches the target before the request.
    let mut with_header = Routes::new();
    with_header.insert(
        ROUTE.into(),
        crate::Route::with_proxy_protocol(target.clone(), "v1"),
    );
    let connection = client.connect("default", with_header, None).await.unwrap();
    let hostname = connection.tunnel.hostname.clone();
    assert_eq!(
        connection.urls()[ROUTE],
        format!("https://{ROUTE}.{hostname}")
    );
    let response = public_request(&relay, &format!("{ROUTE}.{hostname}"), "/pp", b"")
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&response).to_string();
    assert!(
        text.contains("PROXY TCP4 127.0.0.1 0.0.0.0 ") && text.ends_with(" 443 0"),
        "{text}"
    );
    connection.close().await;

    // `route_conflict` with `Fail` stops the tunnel after telling which routes were claimed.
    relay.options(|o| o.attach_error = Some("route_conflict".into()));
    let (events, sink) = recorder();
    let options = crate::ConnectOptions {
        routes: routes(&target),
        on_route_conflict: crate::OnRouteConflict::Fail,
        on_event: Some(sink),
    };
    let error = client.connect_with("default", options).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        "Failed to connect tunnel: Bridge attach failed: route_conflict (another client holds a route)"
    );
    assert_eq!(error.code(), Some("route_conflict"));
    assert!(error.is_fatal());
    assert!(events.lock().contains(&Event::RouteConflict {
        routes: vec![ROUTE.into()]
    }));
    assert_eq!(
        serde_json::to_value(Event::RouteConflict {
            routes: vec![ROUTE.into()]
        })
        .unwrap(),
        json!({"type": "route-conflict", "routes": [ROUTE]})
    );

    // By default it retries.
    let (events, sink) = recorder();
    let pending = tokio::spawn({
        let client = client.clone();
        let target = target.clone();
        async move {
            client
                .connect("default", routes(&target), Some(sink))
                .await
                .map(|_| ())
        }
    });
    wait_for(&events, |e| {
        e == &Event::Disconnected {
            reason: "attach failed: route_conflict".into(),
        }
    })
    .await;
    wait_for(&events, |e| matches!(e, Event::Reconnecting { .. })).await;
    pending.abort();
}
