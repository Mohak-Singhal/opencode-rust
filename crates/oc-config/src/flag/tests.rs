use super::*;
use serde_json::json;

fn doc(experimental: serde_json::Value) -> Entry {
    let info = <crate::schema::Info as crate::decode::Decode>::decode(
        &json!({ "experimental": experimental }),
    )
    .expect("config");
    Entry::Document {
        path: None,
        info: Box::new(info),
        integration: None,
        wellknown: None,
    }
}

fn empty_doc() -> Entry {
    let info = <crate::schema::Info as crate::decode::Decode>::decode(&json!({})).expect("config");
    Entry::Document {
        path: None,
        info: Box::new(info),
        integration: None,
        wellknown: None,
    }
}

fn get(
    entries: &[Entry],
    channel: &str,
    overrides: Option<&str>,
    key: &str,
) -> (bool, &'static str) {
    let s = resolve(entries, channel, overrides)[key];
    (s.enabled, s.source.as_str())
}

/// `every(state)`: every flag in `state`, except `todo` and `opencode_api`, which are opt-in only, so the build
/// defaults and both wildcards leave them off.
fn every(enabled: bool, source: Source) -> IndexMap<&'static str, State> {
    REGISTRY
        .iter()
        .map(|(k, _)| {
            let state = if OPT_IN_ONLY.contains(k)
                || (LOCAL_ONLY.contains(k) && source != Source::Default)
            {
                State {
                    enabled: false,
                    source: Source::Default,
                }
            } else {
                State { enabled, source }
            };
            (*k, state)
        })
        .collect()
}

fn with(
    mut map: IndexMap<&'static str, State>,
    key: &'static str,
    enabled: bool,
    source: Source,
) -> IndexMap<&'static str, State> {
    map.insert(key, State { enabled, source });
    map
}

#[test]
fn registry_order_and_retired_keys() {
    assert_eq!(
        REGISTRY.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        [
            "todo",
            "media_blob",
            "session_asset",
            "artifacts",
            "console_watches",
            "model_promotions",
            "model_speeds",
            "full_codemode",
            "codemode_wait",
            "subagent_join",
            "codemode_repl",
            "codemode_shell_timeout",
            "codemode_agents",
            "machines",
            "home_memory",
            "project_overlay",
            "opencode_api",
            "idle_compaction",
            "compaction_jobs",
            "sqlite_fts",
            "portkey",
            "bifrost",
            "identity_status",
            "browser_stream_tunnel",
            "rich_media",
            "mcp_apps",
            "no_project",
            "sidebar_multi_select",
            "env_secrets"
        ]
    );
    assert_eq!(
        resolve(&[], "latest", None)
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        REGISTRY.iter().map(|(k, _)| *k).collect::<Vec<_>>()
    );
    // 2.4.1 retires `automations`, `video_generate`, `mcp_events` and the `schedules` alias; 2.3.1 retired
    // `background_compaction` and `shell_timeout_background`, 2.3.0 `codemode_vm`.
    for gone in [
        "automations",
        "video_generate",
        "mcp_events",
        "schedules",
        "background_compaction",
        "shell_timeout_background",
        "codemode_vm",
    ] {
        assert!(
            !resolve(&[], "dev", Some(gone)).contains_key(gone),
            "{gone}"
        );
    }
    for gone in ["automations", "video_generate", "schedules", "nope"] {
        assert_eq!(resolve_key(&[], "dev", Some(gone), gone), None, "{gone}");
    }
}

/// `ConfigExperimental.Info`'s annotations: opt-in-only and local-only flags keep the registry's text.
#[test]
fn schema_descriptions() {
    assert_eq!(
        schema_description("media_blob").unwrap(),
        "Store new session media once in a deduplicated blob table instead of inline in every message row. Defaults to on in local and dev builds and off in releases."
    );
    assert_eq!(
        schema_description("full_codemode").unwrap(),
        "Enable the full Code Mode work in progress. Defaults to on in local and dev builds and off in releases."
    );
    assert_eq!(schema_description("todo").unwrap(), REGISTRY[0].1);
    assert!(
        schema_description("opencode_api")
            .unwrap()
            .ends_with("unavailable in releases.")
    );
    assert_eq!(schema_description("mcp_events"), None);
}

/// `flag.test.ts` (2.4.1), case by case.
#[test]
fn applies_build_defaults() {
    for (channel, on) in [
        ("local", true),
        ("dev", true),
        ("beta", false),
        ("latest", false),
        ("my-branch", false),
        ("unknown", false),
    ] {
        assert_eq!(
            resolve(&[], channel, None),
            every(on, Source::Default),
            "{channel}"
        );
    }
}

#[test]
fn todo_is_opt_in_only_on_only_when_named() {
    assert_eq!(get(&[], "dev", Some("all"), "todo"), (false, "default"));
    assert_eq!(get(&[], "latest", Some("todo"), "todo"), (true, "env"));
    assert_eq!(
        get(&[doc(json!({"todo": true}))], "latest", None, "todo"),
        (true, "config")
    );
}

#[test]
fn opencode_api_turns_on_only_by_name_and_only_in_local_and_dev_builds() {
    let resolve_api =
        |channel: &str, overrides: Option<&str>, experimental: Option<serde_json::Value>| {
            let entries: Vec<Entry> = experimental.map(doc).into_iter().collect();
            get(&entries, channel, overrides, "opencode_api")
        };
    assert_eq!(resolve_api("dev", Some("all"), None), (true, "env"));
    assert_eq!(
        resolve_api("local", Some("opencode_api"), None),
        (true, "env")
    );
    assert_eq!(
        resolve_api("dev", None, Some(json!({"opencode_api": true}))),
        (true, "config")
    );
    for channel in ["beta", "latest", "my-branch", "unknown"] {
        assert_eq!(
            [
                resolve_api(channel, Some("opencode_api"), None),
                resolve_api(channel, None, Some(json!({"opencode_api": true})))
            ],
            [(false, "default"), (false, "default")],
            "{channel}"
        );
    }
}

#[test]
fn full_codemode_and_sqlite_fts_follow_build_defaults_overrides_and_wildcards() {
    for key in [
        "full_codemode",
        "codemode_agents",
        "sqlite_fts",
        "browser_stream_tunnel",
    ] {
        assert_eq!(get(&[], "local", None, key), (true, "default"));
        assert_eq!(get(&[], "dev", None, key), (true, "default"));
        assert_eq!(get(&[], "latest", None, key), (false, "default"));
        assert_eq!(get(&[], "latest", Some(key), key), (true, "env"));
        assert_eq!(
            get(&[doc(json!({ key: true }))], "latest", None, key),
            (true, "config")
        );
        assert_eq!(
            get(&[doc(json!({ key: false }))], "dev", None, key),
            (false, "config")
        );
        assert_eq!(
            get(&[], "dev", Some(&format!("-{key}")), key),
            (false, "env")
        );
        assert_eq!(
            get(&[doc(json!({ key: false }))], "latest", Some("all"), key),
            (true, "env")
        );
        assert_eq!(
            get(&[doc(json!({"all_flags": true}))], "latest", None, key),
            (true, "config")
        );
    }
}

#[test]
fn config_overrides_the_default_and_opencode_flags_overrides_config() {
    let flags = resolve(
        &[doc(json!({"full_codemode": true, "machines": false}))],
        "dev",
        Some(" media_blob , -full_codemode,unknown_flag"),
    );
    assert_eq!(
        ["full_codemode", "machines", "media_blob", "artifacts"]
            .map(|k| (flags[k].enabled, flags[k].source)),
        [
            (false, Source::Env),
            (false, Source::Config),
            (true, Source::Env),
            (true, Source::Default)
        ]
    );
}

#[test]
fn reads_experimental_from_the_highest_priority_document_that_sets_it() {
    let shadowed = [
        doc(json!({"full_codemode": true})),
        doc(json!({"subagent_depth": 2})),
        empty_doc(),
    ];
    assert_eq!(
        get(&shadowed, "latest", None, "full_codemode"),
        (false, "default")
    );
    // A document with an empty `experimental` block counts as setting it.
    let shadowed = [doc(json!({"full_codemode": true})), doc(json!({}))];
    assert_eq!(
        get(&shadowed, "latest", None, "full_codemode"),
        (false, "default")
    );
}

#[test]
fn opencode_flags_all_turns_every_flag_on_and_a_minus_key_still_wins() {
    let entries = [doc(json!({"media_blob": false}))];
    assert_eq!(
        resolve(&entries, "latest", Some("all")),
        every(true, Source::Env)
    );
    assert_eq!(
        resolve(&[], "latest", Some(" -media_blob , all, ")),
        with(every(true, Source::Env), "media_blob", false, Source::Env)
    );
    assert_eq!(
        resolve(&entries, "latest", Some("-all")),
        resolve(&entries, "latest", None)
    );
}

#[test]
fn all_flags_turns_every_flag_on_below_opencode_flags_and_a_per_flag_setting() {
    let entries = [doc(json!({"all_flags": true, "media_blob": false}))];
    let expected = with(
        with(
            every(true, Source::Config),
            "media_blob",
            false,
            Source::Config,
        ),
        "artifacts",
        false,
        Source::Env,
    );
    assert_eq!(resolve(&entries, "latest", Some("-artifacts")), expected);
}

#[test]
fn all_flags_false_is_not_a_kill_switch_and_all_flags_in_opencode_flags_does_nothing() {
    assert_eq!(
        resolve(&[doc(json!({"all_flags": false}))], "dev", None),
        every(true, Source::Default)
    );
    assert_eq!(
        resolve(&[], "latest", Some("all_flags")),
        resolve(&[], "latest", None)
    );
}

#[test]
fn a_global_all_flags_survives_a_project_block_and_a_project_all_flags_false_stops_it() {
    let global = doc(json!({"all_flags": true}));
    assert_eq!(
        resolve(
            &[
                global.clone(),
                doc(json!({"subagent_depth": 2, "full_codemode": false}))
            ],
            "latest",
            None
        ),
        with(
            every(true, Source::Config),
            "full_codemode",
            false,
            Source::Config
        )
    );
    assert_eq!(
        resolve(&[global, doc(json!({"all_flags": false}))], "latest", None),
        every(false, Source::Default)
    );
}

/// Retired flags are not resolvable, including the 2.4.1 `mcp_events` flag, which is now enabled by default.
#[test]
fn retired_mcp_events_flag_is_not_resolvable() {
    assert_eq!(
        resolve_key(&[], "latest", Some("mcp_events"), "mcp_events"),
        None
    );
    assert_eq!(
        resolve_key(
            &[doc(json!({"experimental": {"mcp_events": true}}))],
            "latest",
            None,
            "mcp_events"
        ),
        None
    );
    assert!(!resolve(&[], "latest", Some("mcp_events")).contains_key("mcp_events"));
}
