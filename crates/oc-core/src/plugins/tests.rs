//! Unit tests for `plugins`.

use super::catalog::{record_from_json, record_json, skill_files_from_json, skill_files_json};
use super::{
    BUILTIN_PLUGINS, CatalogTransformCache, CatalogValue, POST_START, activation_notifications,
    evict_catalog_cache, evict_catalog_cache_enabled,
};

/// The skill domain's files cross the sidecar as `[[id, [[path, text]]]]`; skills without files are left out.
#[test]
fn builtin_registry_matches_v267_order() {
    assert_eq!(BUILTIN_PLUGINS.len(), 116);
    assert_eq!(BUILTIN_PLUGINS[POST_START], "opencode.config.instruction");
    assert!(!BUILTIN_PLUGINS.contains(&"opencode.tool.env-secret"));
    assert!(!BUILTIN_PLUGINS.contains(&"opencode.tool.wait"));
    for id in [
        "opencode.provider.bifrost",
        "opencode.provider.kong",
        "opencode.provider.openai.persistent-reminders",
        "opencode.provider.portkey",
        "opencode.prompt.kimi",
        "opencode.tool.cross-session",
        "opencode.provider.discovery",
        "opencode.provider.google-ai-plan",
        "opencode.tool.classify",
        "opencode.tool.cancel",
        "opencode.tool.codemode-agents",
    ] {
        assert!(
            BUILTIN_PLUGINS.contains(&id),
            "missing built-in plugin {id}"
        );
    }
}

#[test]
fn skill_files_round_trip() {
    let skill = |id: &str, files: Vec<(&str, &str)>| oc_config::sources::Skill {
        id: id.into(),
        name: id.into(),
        description: None,
        autoinvoke: None,
        path: format!("skill://{id}/SKILL.md").into(),
        content: String::new(),
        files: files
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
    };
    let json = skill_files_json(&[
        skill("deploy", vec![("a.md", "A"), ("b/c.sh", "C")]),
        skill("plain", vec![]),
    ]);
    assert_eq!(
        json,
        serde_json::json!([["deploy", [["a.md", "A"], ["b/c.sh", "C"]]]])
    );
    let back = skill_files_from_json(Some(&json));
    assert_eq!(back.len(), 1);
    assert_eq!(
        back["deploy"],
        vec![
            ("a.md".to_string(), "A".to_string()),
            ("b/c.sh".to_string(), "C".to_string())
        ]
    );
    assert!(skill_files_from_json(None).is_empty());
}

#[test]
fn restarts_notify_in_the_order_their_registrations_close() {
    // `opencode.config.policy` closes last-registered first: skill, then web search, then providers (2.2.5,
    // plugin_live_changes).
    let order: Vec<&str> = activation_notifications(true, true).collect();
    assert_eq!(
        order,
        [
            "skill",
            "websearch",
            "provider",
            "model",
            "integration",
            "command",
            "agent",
            "reference"
        ]
    );
    assert_eq!(
        activation_notifications(true, false).collect::<Vec<_>>(),
        order
    );
    // Without the policy plugin no web search registration closes before the providers'.
    let order: Vec<&str> = activation_notifications(false, true).collect();
    assert_eq!(
        order,
        [
            "skill",
            "provider",
            "model",
            "websearch",
            "integration",
            "command",
            "agent",
            "reference"
        ]
    );
    let order: Vec<&str> = activation_notifications(false, false).collect();
    assert_eq!(
        order,
        [
            "skill",
            "websearch",
            "integration",
            "command",
            "agent",
            "reference"
        ]
    );
}

#[test]
fn plugin_provider_and_model_records_apply_native_package_rewrites() {
    let mut provider = oc_ai::catalog::ProviderInfo::empty("baseten");
    provider.package = "aisdk:@ai-sdk/openai-compatible".into();
    provider.settings = Some(
        serde_json::json!({"baseURL": "https://api.example.test/v1"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let mut model = oc_ai::catalog::ModelInfo::default_for("baseten", "gpt-test");
    model.package = Some("aisdk:@ai-sdk/openai".into());
    let voice = oc_ai::catalog::VoiceEntry {
        id: "gpt-live-1.1".into(),
        name: "GPT-Live 1.1".into(),
        api: "live".into(),
        release_date: "2026-11-19".into(),
    };
    let record = record_from_json(&serde_json::json!({
        "provider": provider,
        "models": [model],
        "voices": [voice],
    }))
    .expect("valid transformed provider record");
    assert_eq!(record.provider.package, "@opencode/ai/providers/baseten");
    assert_eq!(record.voices.len(), 1);
    assert_eq!(record.voices[0].id, "gpt-live-1.1");
    assert_eq!(record.voices[0].api, "live");
    assert_eq!(
        record_json(&record)["voices"][0]["release_date"],
        "2026-11-19"
    );
    let model = record.models.get("gpt-test").expect("transformed model");
    assert_eq!(model.provider_id, "baseten");
    assert_eq!(
        model.package.as_deref(),
        Some("@opencode/ai/providers/openai")
    );
}

/// Phase 8L prototype gate: enabled iff the env value is exactly `"1"`; unset, `"0"`,
/// and anything else keep production behaviour (retain the catalog cache entry).
#[test]
fn evict_catalog_cache_gate_enabled_only_for_exact_one() {
    use std::ffi::OsStr;
    assert!(!evict_catalog_cache_enabled(None));
    assert!(evict_catalog_cache_enabled(Some(OsStr::new("1"))));
    for value in ["", "0", "true", "01", " 1", "1 "] {
        assert!(
            !evict_catalog_cache_enabled(Some(OsStr::new(value))),
            "{value:?} must not enable eviction"
        );
    }
}

/// Phase 8L prototype cache-map behaviour: the same `if !evict { insert }` guard the
/// `provider`/`model` writers use retains nothing when enabled and retains the entry
/// when disabled (control). A full transforming call needs a live `PluginHost` (the
/// concrete Bun sidecar; there is no stub seam in this file), so the transform path
/// itself is not exercised here — see the Phase 8L agent-1 report.
#[test]
fn evict_catalog_cache_skips_retaining_in_cache_map() {
    use std::ffi::OsStr;
    let mut cache = CatalogTransformCache::new();
    let key = ("loc".to_string(), "model".to_string());
    let value = || CatalogValue::Models(indexmap::IndexMap::new(), None);
    if !evict_catalog_cache_enabled(Some(OsStr::new("1"))) {
        cache.insert(key.clone(), (7, 42, value()));
    }
    assert!(
        cache.is_empty() && !cache.contains_key(&key),
        "eviction enabled must retain nothing"
    );
    if !evict_catalog_cache_enabled(None) {
        cache.insert(key.clone(), (7, 42, value()));
    }
    assert!(cache.contains_key(&key), "control must retain the entry");
    let (revision, input, CatalogValue::Models(models, default)) = &cache[&key] else {
        panic!("retained entry must be the models value");
    };
    assert_eq!((*revision, *input), (7, 42));
    assert!(models.is_empty() && default.is_none());
}

/// Phase 8L prototype: the env-reading helper reflects `1` vs unset/`0`, restoring the
/// prior value. Only this test touches this variable, so the mutation is serial here.
#[test]
fn evict_catalog_cache_reads_environment() {
    let prior = std::env::var_os("OPENCODE_E2_EVICT_CATALOG_CACHE");
    // SAFETY: edition 2024 makes `set_var`/`remove_var` unsafe; no other test in this
    // binary reads or writes this variable, and the prior value is restored below.
    unsafe { std::env::set_var("OPENCODE_E2_EVICT_CATALOG_CACHE", "1") };
    assert!(evict_catalog_cache());
    unsafe { std::env::set_var("OPENCODE_E2_EVICT_CATALOG_CACHE", "0") };
    assert!(!evict_catalog_cache());
    match &prior {
        Some(value) => unsafe { std::env::set_var("OPENCODE_E2_EVICT_CATALOG_CACHE", value) },
        None => unsafe { std::env::remove_var("OPENCODE_E2_EVICT_CATALOG_CACHE") },
    }
    assert_eq!(
        std::env::var_os("OPENCODE_E2_EVICT_CATALOG_CACHE"),
        prior,
        "prior environment must be restored"
    );
}
