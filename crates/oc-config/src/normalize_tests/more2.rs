use super::*;

#[test]
fn compaction_leaves() {
    let (encoded, d) = normalized(json!({ "compaction": {
        "buffer": 4000, "reserved": 3000, "background": false, "auto": false, "preserve_recent_tokens": 1000,
        "keep": { "tokens": 2000 }, "tail_turns": 2, "prune": true,
    }}));
    assert_eq!(
        serde_json::to_string(&encoded["compaction"]).unwrap(),
        r#"{"auto":false,"background":false,"keep":{"tokens":2000},"buffer":4000}"#
    );
    assert_eq!(
        d.iter()
            .map(|x| (x.kind, x.path.clone()))
            .collect::<Vec<_>>(),
        vec![
            (
                DiagnosticKind::Unsupported,
                pv(&[&["compaction", "tail_turns"]])[0].clone()
            ),
            (
                DiagnosticKind::Unsupported,
                pv(&[&["compaction", "prune"]])[0].clone()
            ),
            (
                DiagnosticKind::Conflict,
                pv(&[&["compaction", "keep", "tokens"]])[0].clone()
            ),
            (
                DiagnosticKind::Conflict,
                pv(&[&["compaction", "buffer"]])[0].clone()
            ),
        ]
    );
}

// 2.3.1: `compaction.background` decodes like `auto`.
#[test]
fn compaction_background() {
    assert_eq!(
        normalized(json!({ "compaction": { "background": true } })).0["compaction"],
        json!({ "background": true })
    );
    let (encoded, d) = normalized(json!({ "compaction": { "background": "yes", "auto": true } }));
    assert_eq!(encoded["compaction"], json!({ "auto": true }));
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["compaction", "background"]])
    );
    let info = Info::decode(&json!({ "compaction": { "background": false } })).unwrap();
    assert_eq!(info.compaction.unwrap().background, Some(false));
}

// 2.2.5: a buffer is also a share of the window, from "1%" up to (not including) "100%".
#[test]
fn compaction_buffer_percentages() {
    assert_eq!(
        normalized(json!({ "compaction": { "buffer": "12.5%" } })).0["compaction"],
        json!({ "buffer": "12.5%" })
    );
    assert_eq!(
        normalized(json!({ "compaction": { "buffer": "20%" } })).0["compaction"],
        json!({ "buffer": "20%" })
    );
    for buffer in ["0%", "100%", "150%", "5", "05%", "1.%", "-1"] {
        let (encoded, d) = normalized(json!({ "compaction": { "buffer": buffer } }));
        assert!(encoded.get("compaction").is_none(), "{buffer}");
        assert_eq!(
            d.iter()
                .map(|x| (x.kind, x.path.clone()))
                .collect::<Vec<_>>(),
            vec![(
                DiagnosticKind::Invalid,
                pv(&[&["compaction", "buffer"]])[0].clone()
            )],
            "{buffer}"
        );
    }
    // The legacy `reserved` stays a token count.
    let (encoded, d) = normalized(json!({ "compaction": { "reserved": "20%" } }));
    assert!(encoded.get("compaction").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["compaction", "reserved"]])
    );
}

#[test]
fn converts_legacy_prefixed_integration_use_statements() {
    let encoded = normalized(json!({ "policies": [
        { "action": "integration.use", "resource": "mcp:github", "effect": "deny" },
        { "action": "integration.use", "resource": "*", "effect": "deny" },
    ]}))
    .0;
    assert_eq!(
        encoded,
        json!({ "policies": [
            { "action": "mcp.use", "resource": "github", "effect": "deny" },
            { "action": "integration.use", "resource": "*", "effect": "deny" },
        ]})
    );
    let encoded = normalized(json!({ "experimental": { "policies": [
        { "action": "integration.use", "resource": "skill:review", "effect": "deny" },
        { "action": "integration.use", "resource": "plugin:opencode-x", "effect": "allow" },
        { "action": "integration.connect", "resource": "github-copilot", "effect": "deny" },
    ]}}))
    .0;
    assert_eq!(
        encoded["policies"],
        json!([
            { "action": "skill.use", "resource": "review", "effect": "deny" },
            { "action": "plugin.use", "resource": "opencode-x", "effect": "allow" },
            { "action": "integration.connect", "resource": "github-copilot", "effect": "deny" },
        ])
    );
}

#[test]
fn accepts_experimental_artifacts() {
    let (encoded, d) =
        normalized(json!({ "experimental": { "artifacts": true, "subagent_depth": 2 } }));
    assert_eq!(
        encoded["experimental"],
        json!({ "artifacts": true, "subagent_depth": 2 })
    );
    assert!(d.is_empty());
    let (encoded, d) = normalized(json!({ "experimental": { "artifacts": "yes" } }));
    assert!(encoded.get("experimental").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["experimental", "artifacts"]])
    );
}

#[test]
fn enabled_provider_lists() {
    assert_eq!(
        normalized(json!({ "enabled_providers": [] })).0["policies"],
        json!([{ "action": "provider.use", "resource": "*", "effect": "deny" }])
    );
    assert_eq!(
        normalized(json!({ "enabled_providers": [1, "anthropic", false] })).0["policies"],
        json!([
            { "action": "provider.use", "resource": "*", "effect": "deny" },
            { "action": "provider.use", "resource": "anthropic", "effect": "allow" },
        ])
    );
    assert!(
        normalized(json!({ "enabled_providers": [1, false] }))
            .0
            .get("policies")
            .is_none()
    );
    assert!(
        normalized(json!({ "enabled_providers": "anthropic" }))
            .0
            .get("policies")
            .is_none()
    );
}

// "merges migrated, experimental, and native policies in order"
#[test]
fn native_policies_after_migrated() {
    let encoded = normalized(json!({
        "enabled_providers": ["anthropic"],
        "disabled_providers": ["openai"],
        "policies": [{ "action": "provider.use", "resource": "native", "effect": "deny" }],
        "experimental": {
            "portable_shell_scanner": true, "todo": true, "media_blob": true, "part_rows": true, "subagent_depth": 0,
            "location_idle_timeout": "2 hours",
            "policies": [{ "action": "provider.use", "resource": "custom", "effect": "allow" }],
        },
    }))
    .0;
    assert_eq!(
        encoded["experimental"],
        json!({
            "portable_shell_scanner": true,
            "todo": true,
            "media_blob": true,
            "part_rows": true,
            "subagent_depth": 0,
            "location_idle_timeout": "7200000 millis",
        })
    );
    assert_eq!(
        encoded["policies"],
        json!([
            { "action": "provider.use", "resource": "*", "effect": "deny" },
            { "action": "provider.use", "resource": "anthropic", "effect": "allow" },
            { "action": "provider.use", "resource": "openai", "effect": "deny" },
            { "action": "provider.use", "resource": "custom", "effect": "allow" },
            { "action": "provider.use", "resource": "native", "effect": "deny" },
        ])
    );
    let info = Info::decode(&encoded).unwrap();
    assert_eq!(
        serde_json::to_value(&info.experimental).unwrap()["location_idle_timeout"],
        json!("7200000 millis")
    );
}

#[test]
fn never_emits_experimental_policies() {
    assert_eq!(
        normalized(json!({ "experimental": { "policies": [{ "action": "provider.use", "resource": "*", "effect": "deny" }] } })).0,
        json!({ "policies": [{ "action": "provider.use", "resource": "*", "effect": "deny" }] })
    );
}

#[test]
fn expands_numeric_mcp_timeouts_to_every_phase() {
    let (encoded, d) = normalized(json!({ "mcp": {
        "timeout": 4000,
        "servers": {
            "local": { "type": "local", "command": ["local"], "timeout": 6000 },
            "remote": { "type": "remote", "url": "https://remote.example.com", "timeout": 8000 },
            "structured": { "type": "local", "command": ["structured"], "timeout": { "catalog": 9000 } },
            "invalid": { "type": "local", "command": ["invalid"], "timeout": -1 },
        },
    }}));
    assert_eq!(
        encoded["mcp"],
        json!({
            "timeout": { "startup": 4000, "catalog": 4000, "execution": 4000 },
            "servers": {
                "local": { "type": "local", "command": ["local"], "timeout": { "startup": 6000, "catalog": 6000, "execution": 6000 } },
                "remote": { "type": "remote", "url": "https://remote.example.com", "timeout": { "startup": 8000, "catalog": 8000, "execution": 8000 } },
                "structured": { "type": "local", "command": ["structured"], "timeout": { "catalog": 9000 } },
            },
        })
    );
    assert_eq!(
        d.iter()
            .map(|x| (x.kind, x.path.clone()))
            .collect::<Vec<_>>(),
        vec![(
            DiagnosticKind::Invalid,
            pv(&[&["mcp", "servers", "invalid"]])[0].clone()
        )]
    );
}

#[test]
fn unsupported_legacy_settings_without_values() {
    let secret = "do-not-log-this-value";
    let (_, d) = normalized(json!({
        "logLevel": "DEBUG",
        "agent": { "reviewer": { "name": secret, "prompt": "review" } },
        "provider": { "custom": {
            "id": secret, "whitelist": ["model"],
            "models": { "model": { "release_date": secret, "status": "active", "interleaved": true } },
        }},
        "experimental": { "openTelemetry": true },
    }));
    assert_eq!(
        paths(&d, DiagnosticKind::Unsupported),
        pv(&[
            &["logLevel"],
            &["agent", "reviewer", "name"],
            &["provider", "custom", "id"],
            &["provider", "custom", "whitelist"],
            &["provider", "custom", "models", "model", "release_date"],
            &["provider", "custom", "models", "model", "status"],
            &["provider", "custom", "models", "model", "interleaved"],
            &["experimental", "openTelemetry"],
        ])
    );
    assert!(!serde_json::to_string(&d).unwrap().contains(secret));
}

#[test]
fn unsupported_legacy_model_selections() {
    let (encoded, d) = normalized(json!({
        "command": {
            "invalidModel": { "template": "one", "model": "invalid" },
            "invalidVariant": { "template": "two", "model": "anthropic/model", "variant": "bad#variant" },
            "missingModel": { "template": "three", "variant": "high" },
        },
        "agent": { "invalid": { "prompt": "agent", "model": "invalid", "variant": "" } },
    }));
    let keys: Vec<_> = encoded["commands"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, vec!["invalidModel", "invalidVariant", "missingModel"]);
    assert_eq!(
        paths(&d, DiagnosticKind::Unsupported),
        pv(&[
            &["command", "invalidModel", "model"],
            &["command", "invalidVariant", "variant"],
            &["command", "missingModel", "variant"],
            &["agent", "invalid", "model"],
            &["agent", "invalid", "variant"],
        ])
    );
}

#[test]
fn thinking_block_binding_opt_out() {
    let (encoded, _) = normalized(json!({ "provider": { "gateway": { "models": {
        "anthropic": { "options": { "thinking": { "type": "adaptive", "blockBinding": false }, "effort": "high" } },
        "bedrock": { "options": { "reasoningConfig": { "blockBinding": false } } },
        "both": { "options": {
            "thinking": { "type": "adaptive", "blockBinding": false },
            "reasoningConfig": { "type": "adaptive", "blockBinding": false },
        }},
        "untouched": { "options": { "thinking": { "type": "adaptive" } } },
    }}}}));
    let models = &encoded["providers"]["gateway"]["models"];
    assert_eq!(
        models["anthropic"]["compatibility"],
        json!({ "supportsThinkingBlockBinding": false })
    );
    assert_eq!(
        models["anthropic"]["settings"],
        json!({ "thinking": { "type": "adaptive" }, "effort": "high" })
    );
    assert_eq!(models["bedrock"]["settings"], json!({}));
    assert_eq!(
        models["both"]["settings"],
        json!({ "thinking": { "type": "adaptive" }, "reasoningConfig": { "type": "adaptive" } })
    );
    assert_eq!(
        models["untouched"]["settings"],
        json!({ "thinking": { "type": "adaptive" } })
    );
    assert!(models["untouched"].get("compatibility").is_none());
}

#[test]
fn invalid_provider_overlays_skip_only_that_provider() {
    let (encoded, d) = normalized(json!({ "provider": {
        "headers": { "options": { "headers": { "valid": "yes", "invalid": 1 } } },
        "body": { "options": { "body": "not-an-object" } },
        "valid": { "options": { "headers": { "valid": "yes" }, "body": { "trace": true } } },
    }}));
    assert_eq!(
        encoded["providers"],
        json!({ "valid": { "settings": {}, "headers": { "valid": "yes" }, "body": { "trace": true } } })
    );
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[
            &["provider", "headers", "options", "headers"],
            &["provider", "body", "options", "body"]
        ])
    );
}

#[test]
fn standard_provider_migration() {
    let (encoded, _) = normalized(json!({ "provider": {
        "custom": {
            "npm": "@ai-sdk/openai-compatible", "api": "https://api.example.com", "name": "Custom",
            "options": { "baseURL": "x", "apiKey": "k", "extra": 1 },
            "models": { "m": {
                "id": "real", "tool_call": false, "interleaved": { "field": "reasoning_content" },
                "cost": { "input": 1, "output": 2, "cache_read": 0.5, "context_over_200k": { "input": 3, "output": 4 } },
                "limit": { "context": 1000.7, "output": 10 },
                "status": "deprecated",
                "variants": { "high": { "effort": "high" } },
                "provider": { "npm": "@ai-sdk/anthropic" },
            }},
        },
        "azure-cognitive-services": { "npm": "@ai-sdk/openai-compatible", "env": ["AZURE_COGNITIVE_SERVICES_RESOURCE_NAME", "KEY"] },
        "google-vertex-anthropic": { "models": { "claude": {} } },
    }}));
    let p = &encoded["providers"];
    assert_eq!(
        p["custom"]["package"],
        json!("aisdk:@ai-sdk/openai-compatible")
    );
    assert_eq!(
        serde_json::to_string(&p["custom"]["settings"]).unwrap(),
        // 2.2.7: `options.baseURL || api`.
        r#"{"apiKey":"k","baseURL":"x","extra":1}"#
    );
    let m = &p["custom"]["models"]["m"];
    assert_eq!(m["modelID"], json!("real"));
    assert_eq!(
        m["compatibility"],
        json!({ "reasoningField": "reasoning_content" })
    );
    assert_eq!(m["package"], json!("aisdk:@ai-sdk/anthropic"));
    // 2.2.7: only the given capabilities; the rest fall back to the base model's.
    assert_eq!(m["capabilities"], json!({ "tools": false }));
    assert_eq!(
        m["variants"],
        json!([{ "id": "high", "settings": { "effort": "high" } }])
    );
    assert_eq!(
        m["cost"],
        json!([
            { "input": 1, "output": 2, "cache": { "read": 0.5 } },
            { "tier": { "type": "context", "size": 200000 }, "input": 3, "output": 4, "cache": {} },
        ])
    );
    assert_eq!(m["disabled"], json!(true));
    assert_eq!(m["limit"], json!({ "context": 1000, "output": 10 }));
    assert_eq!(p["azure"]["env"], json!(["KEY"]));
    assert_eq!(
        p["azure"]["settings"]["baseURL"],
        json!(
            "https://${AZURE_COGNITIVE_SERVICES_RESOURCE_NAME}.cognitiveservices.azure.com/openai"
        )
    );
    assert!(p["google-vertex"].get("package").is_none());
    assert_eq!(
        p["google-vertex"]["models"]["claude"]["package"],
        json!("aisdk:@ai-sdk/google-vertex/anthropic")
    );
}

/// 2.2.7 v1 fixes: an `api` without `options.baseURL` still sets it, a partial `limit` keeps only what it has,
/// and an inline variant in a legacy model reference wins (`normalization.test.ts` "keeps an inline variant in
/// legacy model references").
#[test]
fn v1_partial_limits_api_and_inline_variants() {
    let (encoded, d) = normalized(json!({
        "provider": { "custom": {
            "api": "https://api.example.com", "options": { "apiKey": "k", "baseURL": "" },
            "models": { "m": { "limit": { "output": 10 }, "modalities": { "input": ["text"] } }, "n": { "limit": {} } },
        } },
        "small_model": "anthropic/claude-haiku-4-5#low",
        "agent": { "reviewer": { "model": "anthropic/claude#high", "variant": "low" } },
        "command": { "review": { "template": "review", "model": "anthropic/claude#high" } },
    }));
    assert!(d.is_empty(), "{d:?}");
    let p = &encoded["providers"]["custom"];
    assert_eq!(p["settings"]["baseURL"], json!("https://api.example.com"));
    assert_eq!(p["models"]["m"]["limit"], json!({ "output": 10 }));
    assert_eq!(
        p["models"]["m"]["capabilities"],
        json!({ "input": ["text"] })
    );
    assert_eq!(p["models"]["n"]["limit"], json!({}));
    assert_eq!(
        encoded["agents"],
        json!({
            "reviewer": { "model": { "providerID": "anthropic", "model": "claude", "variant": "high" } },
            "title": { "model": { "providerID": "anthropic", "model": "claude-haiku-4-5", "variant": "low" } },
        })
    );
    assert_eq!(
        encoded["commands"],
        json!({ "review": { "template": "review", "model": { "providerID": "anthropic", "model": "claude", "variant": "high" } } })
    );
    let info = Info::decode(&encoded).expect("decodes");
    assert!(info.providers.is_some());
}

#[test]
fn legacy_agent_migration_fields() {
    let (encoded, _) = normalized(json!({ "agent": { "a": {
        "model": "anthropic/claude", "variant": "high", "temperature": 0.2, "top_p": 1,
        "prompt": "p", "color": "primary", "maxSteps": 3, "disable": true, "custom": "x",
        "options": { "o": 1 },
    }}}));
    assert_eq!(
        serde_json::to_string(&encoded["agents"]["a"]).unwrap(),
        r##"{"model":{"providerID":"anthropic","model":"claude","variant":"high"},"request":{"body":{"o":1,"custom":"x","temperature":0.2,"top_p":1}},"system":"p","color":"#aaaaaa","steps":3,"disabled":true}"##
    );
}

#[test]
fn explicit_empty_values_preserved() {
    let (encoded, _) = normalized(json!({
        "snapshot": false, "autoshare": false, "references": {}, "commands": {}, "agents": {}, "providers": {},
        "instructions": [], "experimental": { "subagent_depth": 0, "location_idle_timeout": false },
    }));
    assert_eq!(encoded["snapshots"], json!(false));
    for key in ["references", "commands", "agents", "providers"] {
        assert_eq!(encoded[key], json!({}));
    }
    assert_eq!(encoded["instructions"], json!([]));
    assert_eq!(
        encoded["experimental"],
        json!({ "subagent_depth": 0, "location_idle_timeout": false })
    );
    assert!(encoded.get("share").is_none());
}

#[test]
fn autoupdate_and_plugins() {
    let (encoded, d) = normalized(
        json!({ "autoupdate": "notify", "autoshare": true, "plugin": ["a", ["b", { "x": 1 }]], "plugins": ["-c"] }),
    );
    assert_eq!(encoded["update"], json!("notify"));
    assert_eq!(encoded["share"], json!("auto"));
    assert_eq!(
        encoded["plugins"],
        json!(["a", { "package": "b", "options": { "x": 1 } }, "-c"])
    );
    assert!(d.is_empty());
    let (encoded, d) = normalized(json!({ "autoupdate": false, "update": "auto" }));
    assert_eq!(encoded["update"], json!("auto"));
    assert_eq!(paths(&d, DiagnosticKind::Conflict), pv(&[&["update"]]));
}

#[test]
fn schema_is_metadata_and_worktree_trimmed() {
    let (encoded, _) = normalized(
        json!({ "$schema": "https://opencode.ai/config.json", "worktree": { "directory": "  ../wt " } }),
    );
    assert_eq!(encoded["worktree"], json!({ "directory": "../wt" }));
    assert!(
        normalized(json!({ "worktree": { "directory": "   " } }))
            .1
            .len()
            == 1
    );
}

#[test]
fn decodes_configuration_maps_in_source_order() {
    let keys = ["zeta", "build", "alpha", "plan", "mid"];
    let map = |v: Value| Value::Object(keys.iter().map(|k| (k.to_string(), v.clone())).collect());
    let info = migrate_v1(json!({
        "agents": map(json!({})),
        "formatter": map(json!({ "command": ["fmt"], "extensions": [".ts"] })),
        "providers": map(json!({})),
        "commands": map(json!({ "template": "run" })),
    }));
    assert_eq!(
        info.agents.unwrap().keys().cloned().collect::<Vec<_>>(),
        keys
    );
    let Some(crate::schema::Formatter::Entries(f)) = info.formatter else {
        panic!()
    };
    assert_eq!(f.keys().cloned().collect::<Vec<_>>(), keys);
    assert_eq!(
        info.providers.unwrap().keys().cloned().collect::<Vec<_>>(),
        keys
    );
    assert_eq!(
        info.commands.unwrap().keys().cloned().collect::<Vec<_>>(),
        keys
    );
}
