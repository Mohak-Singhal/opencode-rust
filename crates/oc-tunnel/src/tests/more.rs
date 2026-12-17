use super::*;

#[tokio::test]
async fn creates_a_tunnel_and_forwards_tls_connections() {
    let relay = FakeRelay::start(Options::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let client = test_client(&relay, storage.clone());
    let target = target().await;
    let (events, sink) = recorder();
    let connection = step(
        "connect",
        client.connect("default", routes(&target), Some(sink)),
    )
    .await
    .unwrap();
    let hostname = connection.tunnel.hostname.clone();
    assert!(hostname.ends_with(".fake-opentunnel.test"));
    assert_eq!(storage.load("default").unwrap().unwrap().hostname, hostname);
    assert!(!dir.path().join("opentunnel/default/pending.json").exists());

    let response = step(
        "a small request",
        public_request(&relay, &format!("{ROUTE}.{hostname}"), "/hello", b"abc"),
    )
    .await
    .unwrap();
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
    assert!(text.ends_with("POST /hello HTTP/1.1 3"), "{text}");

    // Large bodies in both directions cross many 32 KiB frames.
    let (sni, body) = (format!("{ROUTE}.{hostname}"), vec![b'y'; 2_000_000]);
    let response = step(
        "a large request",
        public_request(&relay, &sni, "/big/3000000", &body),
    )
    .await
    .unwrap();
    assert!(response.len() > 3_000_000);

    // Unknown routes are reset before TLS starts.
    assert!(
        step(
            "an unknown route",
            public_request(&relay, &format!("other.{hostname}"), "/", b"")
        )
        .await
        .is_err()
    );
    assert!(
        step("no route", public_request(&relay, &hostname, "/", b""))
            .await
            .is_err()
    );
    wait_for(&events, |e| {
        matches!(e, Event::ConnectionClosed { error: None, .. })
    })
    .await;

    let log = relay.log();
    let sent = from_client(&log);
    assert_eq!(
        sent[0],
        json!({"type": "attach", "token": storage.load("default").unwrap().unwrap().token, "transport": "ws", "routes": [ROUTE], "client": {"version": "0.1.0", "max_conns": 256}})
    );
    assert!(
        sent.iter()
            .any(|m| m["type"] == "reset" && m["code"] == "unknown_route")
    );
    let csr = log.iter().find_map(|e| e.get("csr")).unwrap();
    assert_eq!(csr["cn"], json!(hostname));
    assert_eq!(csr["dns"], json!([hostname, format!("*.{hostname}")]));
    assert_eq!(csr["signature_valid"], json!(true));
    let create = log
        .iter()
        .find(|e| e["http"] == "POST /api/tunnel")
        .unwrap();
    assert_eq!(create["headers"]["user-agent"], "opentunnel-sdk/0.6.1");
    assert_eq!(create["body"], "{}");
    let upgrade = log
        .iter()
        .find(|e| e["http"] == "GET /api/tunnel/:id/connect")
        .unwrap();
    assert_eq!(upgrade["headers"]["sec-websocket-protocol"], "opentunnel");

    step("close", connection.close()).await;
    wait_for(&events, |e| matches!(e, Event::Stopped { error: None })).await;
    assert_eq!(step("closed", connection.closed()).await, Ok(()));
    wait_log(&relay, |m| {
        m == &json!({"close": {"code": 1000, "reason": ""}})
    })
    .await;

    // A second connect reuses the stored tunnel.
    let again = step(
        "connect again",
        client.connect("default", routes(&target), None),
    )
    .await
    .unwrap();
    assert_eq!(again.tunnel.hostname, hostname);
    assert_eq!(relay.tunnels().len(), 1);
    step("close again", again.close()).await;
}

#[tokio::test]
async fn reconnects_after_drain_close_and_drop_and_answers_pings() {
    let relay = FakeRelay::start(Options::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let target = target().await;
    let (events, sink) = recorder();
    let connection = client
        .connect("default", routes(&target), Some(sink))
        .await
        .unwrap();
    let sni = format!("{ROUTE}.{}", connection.tunnel.hostname);

    relay.ping(json!(1e3));
    wait_log(&relay, |m| m == &json!({"type": "pong", "time_sent": 1000})).await;

    relay.drain("maintenance");
    wait_for(&events, |e| {
        e == &Event::Disconnected {
            reason: "server draining: maintenance".into(),
        }
    })
    .await;
    wait_for(&events, |e| matches!(e, Event::Connected { .. })).await;
    for _ in 0..100 {
        if relay.bridges() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    relay.close_bridges(4000, "bye now");
    wait_for(&events, |e| {
        e == &Event::Disconnected {
            reason: "bridge closed: 4000 bye now".into(),
        }
    })
    .await;
    // After an attached session the backoff restarts at attempt 0.
    assert!(
        events
            .lock()
            .iter()
            .any(|e| matches!(e, Event::Reconnecting { attempt: 1, .. }))
    );
    for _ in 0..100 {
        if relay.bridges() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    relay.drop_bridges();
    wait_for(&events, |e| {
        e == &Event::Disconnected {
            reason: "bridge closed: 1006".into(),
        }
    })
    .await;
    for _ in 0..100 {
        if relay.bridges() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let response = public_request(&relay, &sni, "/after", b"").await.unwrap();
    assert!(String::from_utf8_lossy(&response).ends_with("POST /after HTTP/1.1 0"));
    connection.close().await;
}

#[tokio::test]
async fn fatal_and_retried_failures() {
    let target = target().await;

    // A rejected token stops the tunnel for good.
    let relay = FakeRelay::start(Options {
        attach_error: Some("bad_token".into()),
        ..Options::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let error = client
        .connect("default", routes(&target), None)
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Failed to connect tunnel: Bridge attach failed: bad_token"
    );
    assert_eq!(error.code(), Some("bad_token"));
    assert!(error.is_fatal());

    // A certificate the server will not issue is fatal too.
    let relay = FakeRelay::start(Options {
        fail_issuance: Some("rate limited".into()),
        ..Options::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let error = client.ensure("default").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Certificate issuance failed: rate limited"
    );
    assert!(error.is_fatal());
    // The pending identity stays for a later resume.
    assert!(dir.path().join("opentunnel/default/pending.json").exists());

    // API failures are retried by the caller.
    let relay = FakeRelay::start(Options {
        create_error: Some((503, "ServiceUnavailableError".into())),
        ..Options::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let error = client.ensure("default").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Failed to create tunnel: ServiceUnavailableError: Fake failure"
    );
    assert!(!error.is_fatal());
    // `POST /api/tunnel` is sent again on a 503, six times.
    assert_eq!(
        relay
            .log()
            .iter()
            .filter(|e| e["http"] == "POST /api/tunnel")
            .count(),
        7
    );

    // Other attach errors reconnect with backoff.
    let relay = FakeRelay::start(Options {
        attach_error: Some("replaced".into()),
        ..Options::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(&relay, Storage::at(dir.path().join("opentunnel")));
    let (events, sink) = recorder();
    let pending = tokio::spawn(async move {
        client
            .connect("default", routes(&target), Some(sink))
            .await
            .map(|_| ())
    });
    wait_for(&events, |e| {
        e == &Event::Disconnected {
            reason: "attach failed: replaced".into(),
        }
    })
    .await;
    wait_for(&events, |e| {
        matches!(e, Event::Reconnecting { attempt: 2, .. })
    })
    .await;
    pending.abort();
}

#[tokio::test]
async fn resumes_an_interrupted_issuance_and_picks_up_renewals() {
    let relay = FakeRelay::start(Options {
        issuing_polls: 1000,
        ..Options::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let client = test_client(&relay, storage.clone());
    // Interrupted while the certificate is being issued.
    assert!(
        tokio::time::timeout(Duration::from_millis(500), client.ensure("default"))
            .await
            .is_err()
    );
    assert!(storage.load_pending("default").unwrap().is_some());
    assert!(storage.load("default").unwrap().is_none());
    relay.options(|o| o.issuing_polls = 0);
    relay.clear_log();
    // Resuming binds again (409 while issuing, ignored) and polls until ready.
    let identity = client.ensure("default").await.unwrap();
    assert_eq!(relay.tunnels().len(), 1);
    let log = relay.log();
    assert!(
        log.iter()
            .any(|e| e["http"] == "POST /api/tunnel/:id/certificate")
    );
    assert!(!log.iter().any(|e| e["http"] == "POST /api/tunnel"));
    assert!(storage.load_pending("default").unwrap().is_none());

    // A certificate the server renewed while offline is picked up and saved.
    relay.renew();
    let renewed = client.ensure("default").await.unwrap();
    assert_ne!(renewed.certificate, identity.certificate);
    assert_eq!(
        storage.load("default").unwrap().unwrap().certificate,
        renewed.certificate
    );
}

#[tokio::test]
async fn api_calls_the_certificate_check_and_the_bridge_go_through_the_proxy() {
    let relay = FakeRelay::start(Options::default()).await;
    let proxy = MockProxy::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = client_with(
        &relay,
        Storage::at(dir.path().join("opentunnel")),
        &[("HTTP_PROXY", &proxy.url)],
    );
    let target = target().await;
    let (events, sink) = recorder();
    let connection = client
        .connect("default", routes(&target), Some(sink))
        .await
        .unwrap();
    let hostname = connection.tunnel.hostname.clone();
    // The tunnel works through the proxied bridge.
    let response = public_request(&relay, &format!("{ROUTE}.{hostname}"), "/via", b"")
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&response).ends_with("POST /via HTTP/1.1 0"));
    wait_for(&events, |e| matches!(e, Event::ConnectionClosed { .. })).await;
    connection.close().await;

    let api = format!("http://{}", api_host(&relay));
    let requests = proxy.requests();
    let id = &relay.tunnels()[0].0;
    for expected in [
        format!("POST {api}/api/tunnel HTTP/1.1"),
        format!("POST {api}/api/tunnel/{id}/certificate HTTP/1.1"),
        format!("GET {api}/api/tunnel/{id}/certificate HTTP/1.1"),
        format!("CONNECT {} HTTP/1.1", api_host(&relay)),
    ] {
        assert!(
            requests.contains(&expected),
            "{expected} not in {requests:?}"
        );
    }
    // API calls carry the SDK's user agent, the certificate check Bun's, and every one tells the proxy to keep the
    // connection open as Bun does.
    let gets = proxy.headers(&format!("GET {api}/api/tunnel/{id}/certificate"));
    let agents: Vec<String> = gets
        .iter()
        .filter_map(|h| {
            h.iter()
                .find(|l| l.to_ascii_lowercase().starts_with("user-agent:"))
                .cloned()
        })
        .map(|l| l.split_once(':').unwrap().1.trim().to_string())
        .collect();
    assert!(
        agents.contains(&"opentunnel-sdk/0.6.1".to_string()),
        "{agents:?}"
    );
    assert!(agents.contains(&"Bun/1.4.4".to_string()), "{agents:?}");
    assert!(gets.iter().all(|h| {
        h.iter()
            .any(|l| l.eq_ignore_ascii_case("proxy-connection: Keep-Alive"))
    }));
    // The bridge's CONNECT is exactly Bun's.
    assert_eq!(
        proxy.headers("CONNECT")[0],
        vec![
            format!("Host: {}", api_host(&relay)),
            "Proxy-Connection: Keep-Alive".to_string()
        ]
    );
    // The relay saw nothing directly: everything came through the proxy.
    assert_eq!(
        relay
            .log()
            .iter()
            .filter(|e| e["http"] == "GET /api/tunnel/:id/connect")
            .count(),
        1
    );
}

#[tokio::test]
async fn the_proxy_option_and_its_credentials() {
    let relay = FakeRelay::start(Options::default()).await;
    let proxy = MockProxy::start().await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let with_credentials = proxy.url.replace("http://", "http://u:p%40x@");
    let options = ClientOptions {
        proxy: Some(with_credentials),
        env: Some(crate::proxy::env_of(&[])),
    };
    let client = Client::with_options(relay.api.clone(), storage.clone(), options).unwrap();
    let target = target().await;
    let connection = client
        .connect("default", routes(&target), None)
        .await
        .unwrap();
    connection.close().await;
    let connect = proxy.headers("CONNECT");
    assert_eq!(connect.len(), 1);
    assert!(
        connect[0].contains(&"Proxy-Authorization: Basic dTpwQHg=".to_string()),
        "{connect:?}"
    );
    assert!(
        proxy
            .requests()
            .iter()
            .any(|r| r.starts_with("POST http://127.0.0.1"))
    );

    // Bun's NO_PROXY exempts hosts even from the explicit proxy.
    let before = proxy.requests().len();
    let options = ClientOptions {
        proxy: Some(proxy.url.clone()),
        env: Some(crate::proxy::env_of(&[("NO_PROXY", "127.0.0.1")])),
    };
    let client = Client::with_options(relay.api.clone(), storage, options).unwrap();
    let connection = client
        .connect("default", routes(&target), None)
        .await
        .unwrap();
    connection.close().await;
    assert_eq!(proxy.requests().len(), before);

    // An unusable proxy option fails when the client is made.
    for (proxy, message) in [
        (
            "socks5://127.0.0.1:1080",
            "The proxy option uses an unsupported proxy scheme 'socks5': OpenTunnel connects through http:// and https:// proxies",
        ),
        ("http://[bad", "The proxy option is not a valid proxy URL"),
    ] {
        let options = ClientOptions {
            proxy: Some(proxy.into()),
            env: None,
        };
        let error = Client::with_options(
            relay.api.clone(),
            Storage::at(dir.path().join("x")),
            options,
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), message);
        assert!(error.is_fatal());
    }
}

#[tokio::test]
async fn no_proxy_exempts_hosts_with_each_rule_set() {
    let relay = FakeRelay::start(Options::default()).await;
    let proxy = MockProxy::start().await;
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::at(dir.path().join("opentunnel"));
    let target = target().await;

    // Exempt for both: nothing goes through the proxy.
    let client = client_with(
        &relay,
        storage.clone(),
        &[("HTTP_PROXY", &proxy.url), ("NO_PROXY", "127.0.0.1")],
    );
    client
        .connect("default", routes(&target), None)
        .await
        .unwrap()
        .close()
        .await;
    assert_eq!(proxy.requests(), Vec::<String>::new());

    // `no_proxy` with another port exempts nothing.
    let client = client_with(
        &relay,
        storage.clone(),
        &[("HTTP_PROXY", &proxy.url), ("no_proxy", "127.0.0.1:1")],
    );
    client
        .connect("default", routes(&target), None)
        .await
        .unwrap()
        .close()
        .await;
    let requests = proxy.requests();
    assert!(
        requests.iter().any(|r| r.starts_with("GET http://")),
        "{requests:?}"
    );
    assert!(
        requests.iter().any(|r| r.starts_with("CONNECT ")),
        "{requests:?}"
    );

    // A CIDR range with a port: the SDK's rules (the bridge) exempt the host, Bun's (`fetch`) do not.
    proxy.log.lock().clear();
    let port = relay.api.port().unwrap();
    let no_proxy = format!("127.0.0.0/8:{port}");
    let client = client_with(
        &relay,
        storage,
        &[("HTTP_PROXY", &proxy.url), ("NO_PROXY", &no_proxy)],
    );
    client
        .connect("default", routes(&target), None)
        .await
        .unwrap()
        .close()
        .await;
    let requests = proxy.requests();
    assert!(
        requests.iter().any(|r| r.starts_with("GET http://")),
        "{requests:?}"
    );
    assert!(
        !requests.iter().any(|r| r.starts_with("CONNECT ")),
        "{requests:?}"
    );
}
