use super::*;

#[test]
fn selection_json_roundtrip() {
    assert_eq!(
        Selection::from_json(&json_str("random")),
        Some(Selection::Random)
    );
    assert_eq!(
        Selection::from_json(&json_str("exa")),
        Some(Selection::Provider("exa".into()))
    );
    assert_eq!(
        Selection::from_json(&Value::Bool(false)),
        Some(Selection::Disabled)
    );
    assert_eq!(Selection::from_json(&Value::Bool(true)), None);
    assert_eq!(Selection::from_json(&Value::Null), None);
    assert_eq!(Selection::Disabled.to_json(), Value::Bool(false));
}

#[test]
fn cooldown_millis_parsing() {
    assert_eq!(cooldown_millis(Some("120"), 0.0), 120_000.0);
    assert_eq!(cooldown_millis(Some(" 1.5 "), 0.0), 1_500.0);
    assert_eq!(cooldown_millis(Some("0"), 0.0), 0.0);
    assert_eq!(cooldown_millis(Some("-1"), 0.0), 60_000.0);
    assert_eq!(cooldown_millis(Some(""), 0.0), 60_000.0);
    assert_eq!(cooldown_millis(Some("   "), 0.0), 60_000.0);
    assert_eq!(cooldown_millis(None, 0.0), 60_000.0);
    assert_eq!(cooldown_millis(Some("nope"), 0.0), 60_000.0);
    assert_eq!(
        cooldown_millis(Some("Thu, 01 Jan 1970 00:02:00 GMT"), 0.0),
        120_000.0
    );
    assert_eq!(
        cooldown_millis(Some("Thu, 01 Jan 1970 00:02:00 GMT"), 200_000.0),
        0.0
    );
}

#[test]
fn search_result_json_shape() {
    let result = SearchResult {
        url: "u".into(),
        title: None,
        content: Some("c".into()),
        published: Some(5),
    };
    assert_eq!(
        serde_json::to_string(&result).unwrap(),
        r#"{"url":"u","content":"c","time":{"published":5.0}}"#
    );
    let plain = SearchResult {
        url: "u".into(),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&plain).unwrap(),
        r#"{"url":"u","time":{}}"#
    );
    let parsed: SearchResult =
        serde_json::from_str(r#"{"url":"u","title":"t","time":{"published":1000}}"#).unwrap();
    assert_eq!(parsed.published, Some(1000));
    assert!(serde_json::from_str::<SearchResult>(r#"{"url":"u"}"#).is_err());
}

// ---------- parsing ----------
#[test]
fn exa_parses_blocks() {
    let text = "Title: Effect\nURL: https://effect.website\nPublished: 2026-07-25T00:00:00.000Z\nAuthor: N/A\nHighlights:\nEffect documentation\n\n---\n\nTitle: N/A\nURL: https://b.example\nPublished: N/A\nText: body one\nbody two\n\n---\n\nTitle: no url";
    let results = exa::parse_results(text);
    assert_eq!(
        results,
        vec![
            SearchResult {
                url: "https://effect.website".into(),
                title: Some("Effect".into()),
                content: Some("Effect documentation".into()),
                published: Some(js_date_parse("2026-07-25T00:00:00.000Z").unwrap()),
            },
            SearchResult {
                url: "https://b.example".into(),
                title: None,
                content: Some("body one\nbody two".into()),
                published: None,
            },
        ]
    );
    assert_eq!(results[0].published, Some(1_784_937_600_000));
}

#[test]
fn mcp_parse_response_variants() {
    let decode = |v: &Value| Ok::<_, String>(v.clone());
    assert_eq!(
        parse_response(r#"{"result":{"a":1}}"#, decode).unwrap(),
        Some(serde_json::json!({"a":1}))
    );
    let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"b\":2}}\n\n";
    assert_eq!(
        parse_response(sse, decode).unwrap(),
        Some(serde_json::json!({"b":2}))
    );
    assert_eq!(parse_response("event: ping\n\n", decode).unwrap(), None);
    assert_eq!(parse_response("", decode).unwrap(), None);
    assert!(parse_response(r#"{"jsonrpc":"2.0","error":{}}"#, decode).is_err());
    assert!(parse_response("{not json", decode).is_err());
    assert!(parse_response("data: {\"error\":1}", decode).is_err());
}

#[test]
fn firecrawl_and_tinyfish_text_payloads() {
    let fc = r#"{"success":true,"data":{"web":[{"url":"https://a","title":"A","description":"D"},{"url":"https://b","title":null,"description":""}]}}"#;
    assert_eq!(
        firecrawl::parse_search_response(fc).unwrap(),
        vec![
            SearchResult {
                url: "https://a".into(),
                title: Some("A".into()),
                content: Some("D".into()),
                published: None
            },
            SearchResult {
                url: "https://b".into(),
                ..Default::default()
            },
        ]
    );
    assert!(firecrawl::parse_search_response(r#"{"data":{"web":[]}}"#).is_none());
    assert!(firecrawl::parse_search_response("plain text").is_none());
    let tf =
        r#"{"query":"q","results":[{"position":1,"url":"https://e","title":"E","snippet":""}]}"#;
    assert_eq!(
        tinyfish::parse_search_response(tf).unwrap(),
        vec![SearchResult {
            url: "https://e".into(),
            title: Some("E".into()),
            content: None,
            published: None
        }]
    );
    assert!(tinyfish::parse_search_response(r#"{"results":[{"url":"x"}]}"#).is_none());
}

#[test]
fn parallel_decode_validates_structured_content() {
    let ok = serde_json::json!({
        "content": [{"type": "text", "text": "search results"}],
        "structuredContent": {
            "search_id": "s", "session_id": "x", "warnings": null,
            "usage": [{"name": "sku", "count": 1}],
            "results": [
                {"url": "https://a", "title": "A", "publish_date": "2025-01-02", "excerpts": ["one", "two"]},
                {"url": "https://b", "publish_date": null, "excerpts": []}
            ]
        }
    });
    assert_eq!(
        parallel::decode(&ok).unwrap(),
        vec![
            SearchResult {
                url: "https://a".into(),
                title: Some("A".into()),
                content: Some("one\n\ntwo".into()),
                published: Some(1_735_776_000_000),
            },
            SearchResult {
                url: "https://b".into(),
                ..Default::default()
            },
        ]
    );
    let missing = serde_json::json!({"content": []});
    assert!(parallel::decode(&missing).is_err());
}

#[test]
fn tavily_decode() {
    let body =
        r#"{"query":"q","results":[{"url":"https://e","title":"","content":"C","score":0.9}]}"#;
    assert_eq!(
        tavily::decode(body).unwrap(),
        vec![SearchResult {
            url: "https://e".into(),
            title: Some("".into()),
            content: Some("C".into()),
            published: None
        }]
    );
    assert!(tavily::decode(r#"{"results":[{"url":"x"}]}"#).is_err());
}

#[test]
fn console_normalizes_server() {
    assert_eq!(
        normalize_server("https://opencode.ai/console/").unwrap(),
        "https://opencode.ai/console"
    );
    assert_eq!(
        normalize_server("http://localhost:3000").unwrap(),
        "http://localhost:3000"
    );
    assert_eq!(
        normalize_server("ftp://x").unwrap_err(),
        "Invalid OpenCode server URL: expected HTTP(S)"
    );
    assert_eq!(
        normalize_server("nope").unwrap_err(),
        "Invalid OpenCode server URL: Invalid URL"
    );
}

#[test]
fn date_parse_formats() {
    assert_eq!(js_date_parse("1970-01-01T00:00:01Z"), Some(1000));
    assert_eq!(js_date_parse("1970-01-02"), Some(86_400_000));
    assert_eq!(
        js_date_parse("Thu, 01 Jan 1970 00:02:00 GMT"),
        Some(120_000)
    );
    assert_eq!(js_date_parse("garbage"), None);
}

#[tokio::test]
async fn exa_sends_key_as_query_parameter() {
    let server = mock(200, exa_body(), "").await;
    let store = Arc::new(FakeStore::default());
    store.keys.lock().insert("exa".into(), "exa secret".into());
    let provider = ExaProvider::new(reqwest::Client::new(), store)
        .with_endpoint(format!("{}/mcp", server.url));
    let results = provider.execute("effect typescript").await.unwrap();
    assert_eq!(
        results,
        vec![SearchResult {
            url: "https://effect.website".into(),
            title: Some("Effect".into()),
            content: Some("Effect documentation".into()),
            published: Some(1_784_937_600_000),
        }]
    );
    let requests = server.requests.lock().clone();
    assert_eq!(requests[0].path, "/mcp?exaApiKey=exa+secret");
    assert_eq!(
        requests[0].body,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"web_search_exa","arguments":{"query":"effect typescript","numResults":8}}})
    );
    assert_eq!(
        requests[0].headers["accept"],
        "application/json, text/event-stream"
    );
}

#[tokio::test]
async fn parallel_keeps_its_credential_in_the_authorization_header() {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {
            "content": [{"type": "text", "text": "search results"}],
            "structuredContent": {
                "search_id": "search_1",
                "results": [{"url": "https://effect.website", "title": "Effect", "publish_date": null, "excerpts": ["Effect documentation"]}],
                "warnings": null,
                "usage": [{"name": "sku_search", "count": 1}],
                "session_id": "ses_parallel"
            }
        }
    })
    .to_string();
    let server = mock(200, body, "").await;
    let store = Arc::new(FakeStore::default());
    store
        .keys
        .lock()
        .insert("parallel".into(), "parallel-secret".into());
    let provider = ParallelProvider::new(reqwest::Client::new(), store, ua())
        .with_endpoint(server.url.clone());
    let results = provider.execute("effect layers").await.unwrap();
    assert_eq!(
        results,
        vec![SearchResult {
            url: "https://effect.website".into(),
            title: Some("Effect".into()),
            content: Some("Effect documentation".into()),
            published: None,
        }]
    );
    let request = server.requests.lock()[0].clone();
    assert_eq!(request.headers["authorization"], "Bearer parallel-secret");
    assert_eq!(request.headers["user-agent"], "opencode/test/1.0/opencode");
    assert_eq!(
        request.body["params"],
        serde_json::json!({"name":"web_search","arguments":{"objective":"effect layers","search_queries":["effect layers"]}})
    );
}

#[tokio::test]
async fn tavily_keyless_and_keyed() {
    let body = r#"{"query":"effect typescript","results":[{"url":"https://effect.website","title":"Effect","content":"Effect documentation","score":0.99}]}"#;
    let server = mock(200, body.into(), "").await;
    let store = Arc::new(FakeStore::default());
    let provider = TavilyProvider::new(reqwest::Client::new(), store.clone(), ua())
        .with_endpoint(server.url.clone());
    let results = provider.execute("effect typescript").await.unwrap();
    assert_eq!(results[0].title.as_deref(), Some("Effect"));
    {
        let requests = server.requests.lock();
        assert_eq!(requests[0].headers["x-client-name"], "opencode2");
        assert_eq!(requests[0].headers["x-tavily-access-mode"], "keyless");
        assert!(!requests[0].headers.contains_key("authorization"));
        assert_eq!(
            requests[0].body,
            serde_json::json!({"query":"effect typescript","search_depth":"basic","chunks_per_source":3,"max_results":8})
        );
    }
    store
        .keys
        .lock()
        .insert("tavily".into(), "tavily-secret".into());
    provider.execute("effect typescript").await.unwrap();
    let requests = server.requests.lock();
    assert_eq!(requests[1].headers["authorization"], "Bearer tavily-secret");
    assert!(!requests[1].headers.contains_key("x-tavily-access-mode"));
}

#[tokio::test]
async fn tinyfish_keyless_and_keyed() {
    let inner = serde_json::json!({"query":"effect typescript","results":[{"position":1,"site_name":"effect.website","snippet":"Effect documentation","title":"Effect","url":"https://effect.website"}],"total_results":1,"page":0}).to_string();
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":inner}]}}).to_string();
    let server = mock(200, body, "mcp-session-id: ses_tinyfish\r\n").await;
    let store = Arc::new(FakeStore::default());
    let provider = TinyFishProvider::new(reqwest::Client::new(), store.clone(), ua())
        .with_endpoint(server.url.clone());
    assert_eq!(
        provider.execute("effect typescript").await.unwrap(),
        vec![SearchResult {
            url: "https://effect.website".into(),
            title: Some("Effect".into()),
            content: Some("Effect documentation".into()),
            published: None,
        }]
    );
    store
        .keys
        .lock()
        .insert("tinyfish".into(), "tinyfish-secret".into());
    provider.execute("effect typescript").await.unwrap();
    let requests = server.requests.lock();
    assert_eq!(requests[0].headers["x-tinyfish-access-mode"], "keyless");
    assert!(!requests[0].headers.contains_key("authorization"));
    assert_eq!(requests[0].body["params"]["name"], "search");
    assert!(!requests[0].headers.contains_key("mcp-session-id"));
    // Keyed searches initialize an MCP session first (86755e1ce).
    assert_eq!(requests[1].body["method"], "initialize");
    assert_eq!(requests[1].body["params"]["protocolVersion"], "2025-06-18");
    assert_eq!(requests[1].headers["x-api-key"], "tinyfish-secret");
    assert_eq!(
        requests[2].body,
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    );
    assert_eq!(requests[2].headers["mcp-session-id"], "ses_tinyfish");
    assert_eq!(requests[3].body["method"], "tools/call");
    assert_eq!(requests[3].headers["x-api-key"], "tinyfish-secret");
    assert_eq!(requests[3].headers["mcp-session-id"], "ses_tinyfish");
    assert!(!requests[3].headers.contains_key("x-tinyfish-access-mode"));
}

#[tokio::test]
async fn tinyfish_keyed_search_needs_a_session_id() {
    let server = mock(200, "{}".into(), "").await;
    let store = Arc::new(FakeStore::default());
    store
        .keys
        .lock()
        .insert("tinyfish".into(), "tinyfish-secret".into());
    let provider = TinyFishProvider::new(reqwest::Client::new(), store, ua())
        .with_endpoint(server.url.clone());
    let error = provider.execute("effect typescript").await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("TinyFish MCP initialize did not return an Mcp-Session-Id header"),
        "{error}"
    );
    assert_eq!(server.requests.lock().len(), 1);
}

#[tokio::test]
async fn firecrawl_over_http() {
    let inner =
        r#"{"success":true,"data":{"web":[{"url":"https://a","title":"A","description":"D"}]}}"#;
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":inner}]}}).to_string();
    let server = mock(200, body, "").await;
    let store = Arc::new(FakeStore::default());
    store.keys.lock().insert("firecrawl".into(), "fc".into());
    let provider = FirecrawlProvider::new(reqwest::Client::new(), store, ua())
        .with_endpoint(server.url.clone());
    assert_eq!(
        provider.execute("q").await.unwrap()[0].content.as_deref(),
        Some("D")
    );
    let requests = server.requests.lock();
    assert_eq!(requests[0].headers["authorization"], "Bearer fc");
    assert_eq!(
        requests[0].body["params"]["arguments"],
        serde_json::json!({"query":"q","limit":8})
    );
}

#[tokio::test]
async fn every_provider_reports_rate_limits_as_http_status() {
    let server = mock(429, "Rate limited".into(), "retry-after: 7\r\n").await;
    let store: Arc<dyn WebSearchStore> = Arc::new(FakeStore::default());
    let client = reqwest::Client::new();
    let providers: Vec<Arc<dyn SearchProvider>> = vec![
        Arc::new(ExaProvider::new(client.clone(), store.clone()).with_endpoint(server.url.clone())),
        Arc::new(
            ParallelProvider::new(client.clone(), store.clone(), ua())
                .with_endpoint(server.url.clone()),
        ),
        Arc::new(
            FirecrawlProvider::new(client.clone(), store.clone(), ua())
                .with_endpoint(server.url.clone()),
        ),
        Arc::new(
            TavilyProvider::new(client.clone(), store.clone(), ua())
                .with_endpoint(server.url.clone()),
        ),
        Arc::new(
            TinyFishProvider::new(client.clone(), store.clone(), ua())
                .with_endpoint(server.url.clone()),
        ),
    ];
    for provider in providers {
        let error = provider.execute("limited").await.unwrap_err();
        assert_eq!(error.status, Some(429), "{}", provider.info().id);
        assert_eq!(error.retry_after.as_deref(), Some("7"));
        assert!(
            error
                .message
                .starts_with("StatusCode: non 2xx status code (429 POST ")
        );
    }
}

#[tokio::test]
async fn mcp_body_cap() {
    let big = "x".repeat(MAX_RESPONSE_BYTES + 1);
    let server = mock(200, big, "").await;
    let provider = ExaProvider::new(reqwest::Client::new(), Arc::new(FakeStore::default()))
        .with_endpoint(server.url.clone());
    let error = provider.execute("q").await.unwrap_err();
    assert_eq!(
        error.message,
        "web_search_exa response exceeded 262144 bytes"
    );
    assert_eq!(error.status, None);
}

#[tokio::test]
async fn console_provider_request_and_mismatch() {
    let ok = r#"{"providerID":"exa","results":[{"url":"https://a","time":{"published":5}}]}"#;
    let server = mock(200, ok.into(), "").await;
    let server_url = format!("{}/console/", server.url);
    let credential: ConsoleCredentialFn = Arc::new(move || {
        let server_url = server_url.clone();
        Box::pin(async move {
            Ok(ConsoleCredential {
                token: "tok".into(),
                org_id: Some("org_1".into()),
                server: Some(server_url),
            })
        })
    });
    let provider = ConsoleProvider::new("exa", credential.clone());
    assert_eq!(provider.info().name, "OpenCode Web Search");
    let results = provider.execute("q").await.unwrap();
    assert_eq!(
        results,
        vec![SearchResult {
            url: "https://a".into(),
            published: Some(5),
            ..Default::default()
        }]
    );
    {
        let requests = server.requests.lock();
        assert_eq!(requests[0].path, "/console/api/websearch");
        assert_eq!(requests[0].headers["authorization"], "Bearer tok");
        assert_eq!(requests[0].headers["x-org-id"], "org_1");
        assert_eq!(
            requests[0].body,
            serde_json::json!({"query":"q","providerID":"exa"})
        );
    }
    let other = ConsoleProvider::new("parallel", credential);
    assert_eq!(
        other.execute("q").await.unwrap_err().message,
        "OpenCode web search returned provider exa instead of parallel"
    );
    let missing: ConsoleCredentialFn =
        Arc::new(|| Box::pin(async { Err("OpenCode Console is not connected".to_string()) }));
    assert_eq!(
        ConsoleProvider::new("exa", missing)
            .execute("q")
            .await
            .unwrap_err()
            .message,
        "OpenCode Console is not connected"
    );
}

#[tokio::test]
async fn service_registers_builtins_in_plugin_order() {
    let store = Arc::new(FakeStore::default());
    let service = WebSearch::new(store.clone(), reqwest::Client::new());
    let ids: Vec<_> = service
        .data
        .read()
        .providers
        .iter()
        .map(|p| p.info().id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "exa",
            "firecrawl",
            "parallel",
            "perplexity",
            "tavily",
            "tinyfish"
        ]
    );
    // Perplexity requires an API key (`requiresKey: true`), so it is hidden when no key is set.
    let names_without_key: Vec<_> = service
        .providers()
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names_without_key,
        vec!["Exa", "Firecrawl", "Parallel", "Tavily", "TinyFish"]
    );
    store
        .keys
        .lock()
        .insert("perplexity".into(), "pplx-test-key".into());
    let names: Vec<_> = service
        .providers()
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "Exa",
            "Firecrawl",
            "Parallel",
            "Perplexity",
            "Tavily",
            "TinyFish"
        ]
    );
}
