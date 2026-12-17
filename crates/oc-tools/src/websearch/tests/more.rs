use super::*;

// ---------- service ----------
#[tokio::test]
async fn requires_a_provider_without_registrations() {
    let h = Harness::new();
    assert!(h.service.providers().await.is_empty());
    assert_eq!(
        h.q("unconfigured").await.unwrap_err(),
        WebSearchError::ProviderRequired
    );
}

#[tokio::test]
async fn executes_an_explicit_provider_without_changing_the_default() {
    let h = Harness::new();
    h.register("exa");
    let parallel = h.register("parallel");
    let response = h
        .service
        .query("effect", Some("parallel"), None, &|_| {})
        .await
        .unwrap();
    assert_eq!(
        response,
        Response {
            provider_id: "parallel".into(),
            results: vec![SearchResult {
                url: "https://parallel.example.com".into(),
                title: Some("effect".into()),
                content: Some("parallel: effect".into()),
                published: None,
            }],
        }
    );
    assert_eq!(
        h.q("default").await.unwrap_err(),
        WebSearchError::ProviderRequired
    );
    assert_eq!(parallel.calls(), vec!["effect"]);
    assert_eq!(
        h.service
            .query("x", Some("missing"), None, &|_| {})
            .await
            .unwrap_err(),
        WebSearchError::ProviderNotFound("missing".into())
    );
}

#[tokio::test]
async fn uses_the_configured_default() {
    let h = Harness::new();
    h.register("exa");
    h.register("parallel");
    assert_eq!(
        h.q("layers").await.unwrap_err(),
        WebSearchError::ProviderRequired
    );
    h.service
        .set_config_selection(Some(Selection::Provider("parallel".into())));
    assert_eq!(h.id("configured").await, "parallel");
    h.service
        .set_config_selection(Some(Selection::Provider("exa".into())));
    assert_eq!(
        h.service.default_provider().await.unwrap().unwrap().id,
        "exa"
    );
}

#[tokio::test]
async fn persists_the_selected_provider_in_kv() {
    let h = Harness::new();
    h.register("parallel");
    h.service
        .select(Selection::Provider("parallel".into()))
        .await;
    assert_eq!(
        h.store.kv.lock().get(PROVIDER_KEY),
        Some(&json_str("parallel"))
    );
    assert_eq!(h.id("remembered").await, "parallel");
}

#[tokio::test]
async fn keeps_config_above_the_persisted_selection() {
    let h = Harness::new();
    h.register("exa");
    h.register("parallel");
    h.service
        .select(Selection::Provider("parallel".into()))
        .await;
    h.service
        .set_config_selection(Some(Selection::Provider("exa".into())));
    assert_eq!(h.id("configured").await, "exa");
}

#[tokio::test]
async fn removes_invalid_persisted_selection() {
    let h = Harness::new();
    h.register("exa");
    h.store
        .kv
        .lock()
        .insert(PROVIDER_KEY.into(), Value::Bool(true));
    assert_eq!(
        h.q("x").await.unwrap_err(),
        WebSearchError::ProviderRequired
    );
    assert!(h.store.kv.lock().get(PROVIDER_KEY).is_none());
    h.store
        .kv
        .lock()
        .insert(PROVIDER_KEY.into(), Value::Bool(false));
    assert_eq!(h.q("x").await.unwrap_err(), WebSearchError::Disabled);
    assert_eq!(
        h.store.kv.lock().get(PROVIDER_KEY),
        Some(&Value::Bool(false))
    );
}

#[tokio::test]
async fn keeps_the_random_provider_across_queries_and_default_lookups() {
    let h = Harness::new();
    h.register("exa");
    h.register("parallel");
    h.service.set_config_selection(Some(Selection::Random));
    let first = h.id("first").await;
    assert!(["exa", "parallel"].contains(&first.as_str()));
    assert_eq!(
        h.service.default_provider().await.unwrap().unwrap().id,
        first
    );
    let results = futures::future::join_all((0..10).map(|_| h.q("next"))).await;
    assert!(results.into_iter().all(|r| r.unwrap().provider_id == first));
}

#[tokio::test]
async fn preserves_persisted_random_selection() {
    let h = Harness::new();
    h.register("exa");
    h.register("parallel");
    h.store
        .kv
        .lock()
        .insert(PROVIDER_KEY.into(), json_str("random"));
    let first = h.id("legacy").await;
    assert_eq!(h.id("sticky").await, first);
    h.service.select(Selection::Random).await;
    assert_eq!(
        h.store.kv.lock().get(PROVIDER_KEY),
        Some(&json_str("random"))
    );
    assert_eq!(h.id("canonical").await, first);
}

#[tokio::test]
async fn fails_over_on_rate_limits_and_keeps_the_replacement_after_cooldown() {
    let h = Harness::new();
    let exa = h.register("exa");
    let parallel = h.register("parallel");
    h.service.set_config_selection(Some(Selection::Random));
    let first = h.id("first").await;
    let (lim, rep) = if first == "exa" {
        (exa, parallel)
    } else {
        (parallel, exa)
    };
    lim.fail(Some(limited()));
    let progress = Mutex::new(Vec::<String>::new());
    let response = h
        .service
        .query("retry", None, None, &|p| progress.lock().push(p.id.clone()))
        .await
        .unwrap();
    assert_eq!(response.provider_id, rep.id);
    assert_eq!(*progress.lock(), vec![lim.id.clone(), rep.id.clone()]);
    assert_eq!(lim.calls().last().unwrap(), "retry");
    assert_eq!(rep.calls(), vec!["retry"]);

    lim.fail(None);
    h.advance(59_000.0);
    assert_eq!(h.id("cooling").await, rep.id);
    assert_eq!(lim.calls().len(), 2);
    h.advance(1_000.0);
    assert_eq!(h.id("still sticky").await, rep.id);
    rep.fail(Some(limited()));
    assert_eq!(h.id("recovered").await, lim.id);
}

#[tokio::test]
async fn fails_promptly_when_all_providers_are_cooling_down() {
    let h = Harness::new();
    let providers = [
        h.register("exa"),
        h.register("parallel"),
        h.register("tavily"),
    ];
    h.service.select(Selection::Random).await;
    for p in &providers {
        p.fail(Some(limited()));
    }
    assert!(matches!(
        h.q("limited").await,
        Err(WebSearchError::Request { .. })
    ));
    assert_eq!(
        providers
            .iter()
            .map(|p| p.calls().len())
            .collect::<Vec<_>>(),
        vec![1, 1, 1]
    );
    assert!(h.service.default_provider().await.unwrap().is_some());
    assert!(matches!(
        h.q("still limited").await,
        Err(WebSearchError::Request { .. })
    ));
    assert_eq!(
        providers
            .iter()
            .map(|p| p.calls().len())
            .collect::<Vec<_>>(),
        vec![1, 1, 1]
    );
}

#[tokio::test]
async fn tries_each_provider_once_even_with_zero_cooldown() {
    let h = Harness::new();
    let providers = [h.register("exa"), h.register("parallel")];
    h.service.select(Selection::Random).await;
    for p in &providers {
        p.fail(Some(http_error(429, Some("0"))));
    }
    assert!(matches!(
        h.q("limited").await,
        Err(WebSearchError::Request { .. })
    ));
    assert_eq!(
        providers
            .iter()
            .map(|p| p.calls().len())
            .collect::<Vec<_>>(),
        vec![1, 1]
    );
}

#[tokio::test]
async fn respects_retry_after_and_recovers_after_cooldown() {
    for (header, millis) in [
        (Some("120"), 120_000.0),
        (Some("Thu, 01 Jan 1970 00:02:00 GMT"), 120_000.0),
        (None, 60_000.0),
        (Some("invalid"), 60_000.0),
        (Some(""), 60_000.0),
        (Some("-1"), 60_000.0),
    ] {
        let h = Harness::new();
        let provider = h.register("exa");
        h.service.select(Selection::Random).await;
        provider.fail(Some(http_error(429, header)));
        assert!(
            matches!(h.q("limited").await, Err(WebSearchError::Request { .. })),
            "{header:?}"
        );
        provider.fail(None);
        h.advance(millis - 1.0);
        assert!(
            matches!(h.q("early").await, Err(WebSearchError::Request { .. })),
            "{header:?}"
        );
        assert_eq!(provider.calls().len(), 1, "{header:?}");
        h.advance(1.0);
        assert_eq!(h.id("recovered").await, "exa", "{header:?}");
        assert_eq!(provider.calls().len(), 2);
    }
}

#[tokio::test]
async fn does_not_rotate_or_cool_down_for_other_failures() {
    let h = Harness::new();
    let exa = h.register("exa");
    let parallel = h.register("parallel");
    h.service.select(Selection::Random).await;
    let first = h.id("first").await;
    let (provider, other) = if first == "exa" {
        (&exa, &parallel)
    } else {
        (&parallel, &exa)
    };
    for cause in [
        http_error(401, None),
        http_error(500, None),
        ProviderError::new("timeout"),
    ] {
        provider.fail(Some(cause.clone()));
        let error = h.q("failure").await.unwrap_err();
        assert_eq!(
            error,
            WebSearchError::Request {
                provider_id: first.clone(),
                error: cause
            }
        );
        assert_eq!(
            h.service.default_provider().await.unwrap().unwrap().id,
            first
        );
    }
    provider.fail(None);
    assert_eq!(h.id("recovered").await, first);
    assert!(other.calls().is_empty());
}

#[tokio::test]
async fn does_not_fail_over_fixed_or_explicit_providers() {
    let h = Harness::new();
    let exa = h.register("exa");
    let parallel = h.register("parallel");
    exa.fail(Some(limited()));
    h.service.select(Selection::Provider("exa".into())).await;
    assert_eq!(request_provider(&h.q("fixed").await.unwrap_err()), "exa");
    h.service.select(Selection::Random).await;
    let error = h
        .service
        .query("explicit", Some("exa"), Some("ses_a"), &|_| {})
        .await
        .unwrap_err();
    assert_eq!(request_provider(&error), "exa");
    assert_eq!(exa.calls().len(), 2);
    assert!(parallel.calls().is_empty());
}

#[tokio::test]
async fn reselects_when_the_active_provider_is_removed() {
    let h = Harness::new();
    h.register("exa");
    h.service.select(Selection::Random).await;
    assert_eq!(h.id("first").await, "exa");
    h.register("parallel");
    assert_eq!(h.id("still sticky").await, "exa");
    h.service.remove_provider("exa");
    assert_eq!(h.id("removed").await, "parallel");
}

#[tokio::test]
async fn uses_updated_registrations_for_the_sticky_provider() {
    let h = Harness::new();
    let exa = h.register("exa");
    h.service.select(Selection::Random).await;
    assert_eq!(h.q("original").await.unwrap().results.len(), 1);
    h.service.add_provider(Arc::new(Fake {
        id: "exa".into(),
        name: "Updated Exa".into(),
        calls: Mutex::new(vec![]),
        failure: Mutex::new(None),
        empty: true,
    }));
    assert_eq!(
        h.service.default_provider().await.unwrap(),
        Some(ProviderInfo {
            id: "exa".into(),
            name: "Updated Exa".into()
        })
    );
    assert!(h.q("updated").await.unwrap().results.is_empty());
    h.service.add_provider(exa.clone());
    assert_eq!(h.q("restored").await.unwrap().results.len(), 1);
    assert_eq!(exa.calls(), vec!["original", "restored"]);
}

#[tokio::test]
async fn keeps_independent_session_affinities() {
    let h = Harness::new();
    h.register("exa");
    h.register("parallel");
    h.register("tavily");
    h.service.select(Selection::Random).await;
    let first = futures::future::join_all((0..8).map(|_| h.qs("parallel", "ses_first"))).await;
    let second = futures::future::join_all((0..8).map(|_| h.qs("parallel", "ses_second"))).await;
    let ids = |group: Vec<Result<Response, WebSearchError>>| {
        group
            .into_iter()
            .map(|r| r.unwrap().provider_id)
            .collect::<HashSet<_>>()
    };
    let first = ids(first);
    let second = ids(second);
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_eq!(
        &h.qs("later", "ses_first").await.unwrap().provider_id,
        first.iter().next().unwrap()
    );
    assert_eq!(
        &h.qs("later", "ses_second").await.unwrap().provider_id,
        second.iter().next().unwrap()
    );
}

#[tokio::test]
async fn does_not_overwrite_peer_or_location_affinity_when_a_session_switches() {
    let h = Harness::new();
    let exa = h.register("exa");
    h.service.select(Selection::Random).await;
    h.q("location").await.unwrap();
    h.qs("first", "ses_first").await.unwrap();
    h.qs("second", "ses_second").await.unwrap();
    h.register("parallel");
    exa.fail(Some(limited()));
    assert_eq!(
        h.qs("switch", "ses_first").await.unwrap().provider_id,
        "parallel"
    );
    assert_eq!(
        h.service.default_provider().await.unwrap().unwrap().id,
        "exa"
    );
    exa.fail(None);
    h.advance(60_000.0);
    assert_eq!(h.qs("peer", "ses_second").await.unwrap().provider_id, "exa");
    assert_eq!(h.id("location").await, "exa");
    assert_eq!(
        h.qs("sticky replacement", "ses_first")
            .await
            .unwrap()
            .provider_id,
        "parallel"
    );
}

#[tokio::test]
async fn shares_cooldowns_without_sending_a_peer_back() {
    let h = Harness::new();
    let exa = h.register("exa");
    h.service.select(Selection::Random).await;
    h.qs("first", "ses_first").await.unwrap();
    h.qs("second", "ses_second").await.unwrap();
    h.register("parallel");
    exa.fail(Some(http_error(429, Some("120"))));
    h.qs("switch", "ses_first").await.unwrap();
    assert_eq!(
        h.qs("peer", "ses_second").await.unwrap().provider_id,
        "parallel"
    );
    assert_eq!(exa.calls().len(), 3);
    exa.fail(None);
    h.advance(120_000.0);
    assert_eq!(
        h.qs("sticky peer", "ses_second").await.unwrap().provider_id,
        "parallel"
    );
}

#[tokio::test]
async fn keeps_fixed_and_explicit_providers_pinned_with_session_context() {
    let h = Harness::new();
    let exa = h.register("exa");
    let parallel = h.register("parallel");
    exa.fail(Some(limited()));
    h.service.select(Selection::Provider("exa".into())).await;
    assert_eq!(
        request_provider(&h.qs("fixed", "ses_first").await.unwrap_err()),
        "exa"
    );
    h.service.select(Selection::Random).await;
    let error = h
        .service
        .query("explicit", Some("exa"), Some("ses_first"), &|_| {})
        .await
        .unwrap_err();
    assert_eq!(request_provider(&error), "exa");
    assert!(parallel.calls().is_empty());
}

#[tokio::test]
async fn forgets_session_affinity() {
    let h = Harness::new();
    h.register("exa");
    h.service.select(Selection::Random).await;
    h.qs("seed", "ses_first").await.unwrap();
    h.service.forget_session("ses_first");
    h.service.remove_provider("exa");
    h.register("parallel");
    assert_eq!(
        h.qs("new affinity", "ses_first").await.unwrap().provider_id,
        "parallel"
    );
    h.register("exa");
    assert_eq!(
        h.qs("still new affinity", "ses_first")
            .await
            .unwrap()
            .provider_id,
        "parallel"
    );
}

#[tokio::test]
async fn fails_when_disabled_and_falls_back_when_default_missing() {
    let h = Harness::new();
    h.register("exa");
    h.service.set_config_selection(Some(Selection::Disabled));
    assert_eq!(h.q("disabled").await.unwrap_err(), WebSearchError::Disabled);
    assert_eq!(
        h.service.default_provider().await.unwrap_err(),
        WebSearchError::Disabled
    );
    h.service
        .set_config_selection(Some(Selection::Provider("missing".into())));
    assert_eq!(
        h.q("fallback").await.unwrap_err(),
        WebSearchError::ProviderRequired
    );
}

#[tokio::test]
async fn removes_provider_registrations_and_sorts_by_name() {
    let h = Harness::new();
    h.service.add_provider(Arc::new(Fake {
        name: "tinyFish".into(),
        ..take(Fake::new("b"))
    }));
    h.service.add_provider(Arc::new(Fake {
        name: "Exa".into(),
        ..take(Fake::new("a"))
    }));
    h.service.add_provider(Arc::new(Fake {
        name: "Tavily".into(),
        ..take(Fake::new("c"))
    }));
    let names: Vec<_> = h
        .service
        .providers()
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, vec!["Exa", "Tavily", "tinyFish"]);
    h.service.remove_provider("a");
    assert_eq!(h.service.providers().await.len(), 2);
}

#[test]
fn integrations_match_upstream() {
    let list = integrations();
    assert_eq!(
        list.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec![
            "exa",
            "firecrawl",
            "parallel",
            "perplexity",
            "tavily",
            "tinyfish"
        ]
    );
    assert_eq!(list[1].name, "Firecrawl");
    assert_eq!(
        list[1].methods,
        vec![
            IntegrationMethod::Key,
            IntegrationMethod::Env {
                names: vec!["FIRECRAWL_API_KEY".into()]
            }
        ]
    );
    assert_eq!(list[3].name, "Perplexity");
    assert_eq!(list[5].name, "TinyFish");
}
