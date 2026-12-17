use super::*;

#[test]
fn accepts_tool_use_without_losing_statement_order() {
    let policies = json!([
        { "action": "tool.use", "effect": "deny", "resource": "shell:*" },
        { "action": "tool.use", "effect": "allow", "resource": "shell:git *" },
        { "action": "tool.use", "effect": "deny", "resource": "shell:git push *" },
    ]);
    let (encoded, d) = normalized(json!({ "experimental": { "policies": policies } }));
    assert!(d.is_empty());
    let info = Info::decode(&encoded).unwrap();
    assert_eq!(
        serde_json::to_value(info.policies.unwrap()).unwrap(),
        policies
    );
}

#[test]
fn drops_unsupported_policy_actions() {
    let (encoded, d) = normalized(json!({ "experimental": { "policies": [
        { "action": "permission", "effect": "allow", "resource": "*" },
        { "action": "tool.use", "effect": "deny", "resource": "shell:*" },
        { "action": "future.use", "effect": "deny", "resource": "*" },
    ]}}));
    assert_eq!(
        encoded["policies"],
        json!([{ "action": "tool.use", "resource": "shell:*", "effect": "deny" }])
    );
    assert_eq!(
        d.iter().map(|x| x.path.clone()).collect::<Vec<_>>(),
        pv(&[
            &["experimental", "policies", "0"],
            &["experimental", "policies", "2"]
        ])
    );
}

#[test]
fn rejects_every_non_object_root() {
    for input in [
        json!(null),
        json!([]),
        json!("config"),
        json!(true),
        json!(1),
    ] {
        assert_eq!(
            normalize(&input),
            NormalizeResult::Rejected {
                diagnostics: vec![Diagnostic {
                    kind: DiagnosticKind::Invalid,
                    path: vec!["$".into()],
                    message: "rejected configuration because its root is not an object",
                }]
            }
        );
    }
}

#[test]
fn keeps_unrelated_native_fields_with_legacy_field() {
    let (encoded, _) =
        normalized(json!({ "snapshot": false, "agents": { "reviewer": { "system": "Use V2" } } }));
    let info = Info::decode(&encoded).unwrap();
    assert_eq!(info.snapshots, Some(false));
    assert_eq!(
        info.agents.unwrap()["reviewer"].system.as_deref(),
        Some("Use V2")
    );
}

#[test]
fn canonicalizes_warming_durations() {
    let (encoded, _) =
        normalized(json!({ "warming": { "interval": "4 minutes", "duration": "30 minutes" } }));
    assert_eq!(
        encoded["warming"],
        json!({ "interval": "240000 millis", "duration": "1800000 millis" })
    );
    let info = Info::decode(&encoded).unwrap();
    let Some(crate::schema::Warming::Settings(w)) = info.warming else {
        panic!()
    };
    let Some(crate::schema::WarmingInterval::Duration(interval)) = w.interval else {
        panic!()
    };
    assert_eq!(interval.to_millis(), 240_000.0);
    assert_eq!(w.duration.unwrap().to_millis(), 1_800_000.0);
}

/// 2.2.7: `warming.interval: "auto"` and provider/model `cache.warming` (`boolean | {interval?, duration?}` with
/// raw strings) decode and round-trip; an invalid `cache.warming` is an error.
#[test]
fn accepts_auto_warming_and_cache_warming() {
    let (encoded, d) = normalized(json!({
        "warming": { "interval": "auto", "duration": "30 minutes" },
        "providers": { "p": {
            "settings": { "cache": { "warming": { "interval": "auto", "duration": "1 hour" }, "ttl": "1h" } },
            "models": { "m": { "settings": { "cache": { "warming": false } } } },
        } },
    }));
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(
        encoded["warming"],
        json!({ "interval": "auto", "duration": "1800000 millis" })
    );
    let info = Info::decode(&encoded).unwrap();
    let value = serde_json::to_value(&info).unwrap();
    assert_eq!(
        value["warming"],
        json!({ "interval": "auto", "duration": "1800000 millis" })
    );
    assert_eq!(
        serde_json::to_string(&value["providers"]["p"]["settings"]["cache"]).unwrap(),
        r#"{"ttl":"1h","warming":{"interval":"auto","duration":"1 hour"}}"#
    );
    assert_eq!(
        value["providers"]["p"]["models"]["m"]["settings"]["cache"],
        json!({ "warming": false })
    );
    let (encoded, d) = normalized(
        json!({ "providers": { "p": { "settings": { "cache": { "warming": "yes" } } } } }),
    );
    assert_eq!(encoded["providers"], json!({}));
    assert_eq!(
        d.iter()
            .map(|x| (x.kind.as_str(), x.log_path()))
            .collect::<Vec<_>>(),
        [("invalid", "$.providers.p".to_string())]
    );
}

#[test]
fn merges_named_maps_native_precedence() {
    let (encoded, d) = normalized(json!({
        "reference": { "legacy": { "path": "../legacy" }, "duplicate": { "path": "../old" } },
        "references": { "native": { "path": "../native" }, "duplicate": { "path": "../new" } },
        "command": { "legacy": { "template": "legacy" }, "duplicate": { "template": "old" } },
        "commands": { "native": { "template": "native" }, "duplicate": { "template": "new" } },
    }));
    assert_eq!(
        serde_json::to_string(&encoded["references"]).unwrap(),
        r#"{"legacy":{"path":"../legacy"},"duplicate":{"path":"../new"},"native":{"path":"../native"}}"#
    );
    assert_eq!(
        encoded["commands"],
        json!({ "legacy": { "template": "legacy" }, "native": { "template": "native" }, "duplicate": { "template": "new" } })
    );
    assert_eq!(
        paths(&d, DiagnosticKind::Conflict),
        pv(&[&["references", "duplicate"], &["commands", "duplicate"]])
    );
}

#[test]
fn canonical_equal_duplicates_are_not_conflicts() {
    let (_, d) = normalized(json!({
        "snapshot": false, "snapshots": false,
        "reference": { "docs": { "path": "../docs" } }, "references": { "docs": { "path": "../docs" } },
        "agent": { "reviewer": { "prompt": "same" } }, "agents": { "reviewer": { "system": "same" } },
        "provider": { "custom": { "name": "same" } }, "providers": { "custom": { "name": "same" } },
        "compaction": { "preserve_recent_tokens": 1000, "keep": { "tokens": 1000 } },
    }));
    assert!(paths(&d, DiagnosticKind::Conflict).is_empty(), "{d:?}");
}

#[test]
fn agent_then_mode_then_native_precedence() {
    let (encoded, d) = normalized(json!({
        "agent": { "reviewer": { "prompt": "agent" }, "agentOnly": { "prompt": "agent-only" } },
        "mode": { "reviewer": { "prompt": "mode" }, "modeOnly": { "prompt": "mode-only" } },
        "agents": { "reviewer": { "system": "native" }, "nativeOnly": { "system": "native-only" } },
    }));
    assert_eq!(
        encoded["agents"],
        json!({
            "reviewer": { "system": "native" },
            "agentOnly": { "system": "agent-only" },
            "modeOnly": { "system": "mode-only", "mode": "primary" },
            "nativeOnly": { "system": "native-only" },
        })
    );
    assert_eq!(
        paths(&d, DiagnosticKind::Conflict),
        pv(&[&["agents", "reviewer"], &["agents", "reviewer"]])
    );
    assert!(Info::decode(&encoded).is_some());
}

#[test]
fn renames_legacy_provider_ids_in_model() {
    assert_eq!(
        normalized(json!({ "model": "google-vertex-anthropic/claude#high" })).0["model"],
        json!({ "providerID": "google-vertex", "model": "claude", "variant": "high" })
    );
    assert_eq!(
        normalized(
            json!({ "model": { "providerID": "azure-cognitive-services", "model": "deployment" } })
        )
        .0["model"],
        json!({ "providerID": "azure", "model": "deployment" })
    );
    assert_eq!(
        normalized(json!({ "model": "anthropic/claude" })).0["model"],
        json!({ "providerID": "anthropic", "model": "claude" })
    );
}

#[test]
fn small_model_migrates_to_title_agent() {
    let (encoded, d) = normalized(json!({ "small_model": "anthropic/claude-haiku-4-5" }));
    assert_eq!(
        encoded["agents"],
        json!({ "title": { "model": { "providerID": "anthropic", "model": "claude-haiku-4-5" } } })
    );
    assert!(d.is_empty());
    let (encoded, d) = normalized(json!({
        "small_model": "anthropic/claude-haiku-4-5",
        "agent": { "title": { "prompt": "Custom title prompt" } },
    }));
    assert_eq!(
        encoded["agents"],
        json!({ "title": { "model": { "providerID": "anthropic", "model": "claude-haiku-4-5" }, "system": "Custom title prompt" } })
    );
    assert!(d.is_empty());
}

#[test]
fn invalid_small_model_is_omitted_without_value() {
    let secret = "do-not-log-this-value";
    let (encoded, d) = normalized(json!({ "small_model": secret }));
    assert!(encoded.get("agents").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Unsupported),
        pv(&[&["small_model"]])
    );
    assert!(!serde_json::to_string(&d).unwrap().contains(secret));
}

#[test]
fn recovers_malformed_named_entries() {
    let (encoded, d) = normalized(json!({
        "command": { "fallback": { "template": "legacy" } },
        "commands": { "fallback": { "template": 1 }, "valid": { "template": "native" }, "invalid": { "template": false } },
        "providers": { "valid": { "name": "Valid" }, "invalid": { "env": [1] } },
    }));
    assert_eq!(
        encoded["commands"],
        json!({ "fallback": { "template": "legacy" }, "valid": { "template": "native" } })
    );
    assert_eq!(
        encoded["providers"],
        json!({ "valid": { "name": "Valid" } })
    );
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[
            &["commands", "fallback"],
            &["commands", "invalid"],
            &["providers", "invalid"]
        ])
    );
}

#[test]
fn partial_capabilities_accepted() {
    let input = json!({ "providers": { "demo": { "name": "Demo", "models": { "demo": { "name": "Demo", "capabilities": { "input": ["text"], "output": ["text"] } } } } } });
    let (encoded, d) = normalized(input.clone());
    assert!(d.is_empty());
    assert_eq!(encoded["providers"], input["providers"]);
}

/// 2.3.0: `capabilities.freeform` lists the tool input formats a model takes (`Tool.FreeformFormat`); an unknown
/// format makes the provider entry invalid.
#[test]
fn freeform_capabilities_accepted() {
    let input = json!({ "providers": { "demo": { "name": "Demo", "models": {
        "demo": { "name": "Demo", "capabilities": { "tools": true, "freeform": ["text", "regex"], "temperature": false } },
        "off": { "capabilities": { "freeform": [] } },
    } } } });
    let (encoded, d) = normalized(input.clone());
    assert!(d.is_empty());
    assert_eq!(encoded["providers"], input["providers"]);
    let info = Info::decode(&encoded).unwrap();
    let models = &info.providers.as_ref().unwrap()["demo"]
        .models
        .as_ref()
        .unwrap();
    let freeform = |id: &str| {
        serde_json::to_value(&models[id].capabilities.as_ref().unwrap().freeform).unwrap()
    };
    assert_eq!(freeform("demo"), json!(["text", "regex"]));
    assert_eq!(freeform("off"), json!([]));

    let (encoded, d) = normalized(
        json!({ "providers": { "demo": { "models": { "m": { "capabilities": { "freeform": ["grammar"] } } } } } }),
    );
    assert!(encoded.get("providers").is_none() || encoded["providers"].get("demo").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["providers", "demo"]])
    );
}

#[test]
fn retired_alias_used_when_canonical_malformed() {
    let (encoded, d) = normalized(json!({
        "provider": { "azure-cognitive-services": { "models": { "deployment": {} } }, "azure": { "env": [1] } },
    }));
    assert!(
        encoded["providers"]["azure"]["models"]
            .get("deployment")
            .is_some()
    );
    assert!(paths(&d, DiagnosticKind::Invalid).contains(&pv(&[&["provider", "azure"]])[0]));
}

#[test]
fn permission_source_order_and_native_append() {
    let (encoded, _) = normalized(json!({
        "tools": { "bash": true, "write": false },
        "permission": { "read": "allow", "custom": { "first": "deny", "second": "ask" }, "task": "allow" },
        "permissions": [{ "action": "native", "resource": "*", "effect": "deny" }],
    }));
    assert_eq!(
        encoded["permissions"],
        json!([
            { "action": "shell", "resource": "*", "effect": "allow" },
            { "action": "edit", "resource": "*", "effect": "deny" },
            { "action": "read", "resource": "*", "effect": "allow" },
            { "action": "custom", "resource": "first", "effect": "deny" },
            { "action": "custom", "resource": "second", "effect": "ask" },
            { "action": "subagent", "resource": "*", "effect": "allow" },
            { "action": "native", "resource": "*", "effect": "deny" },
        ])
    );
}

#[test]
fn legacy_agent_and_mode_permission_order() {
    for key in ["agent", "mode"] {
        let build = json!({
            "tools": { "write": false, "read": true },
            "permission": { "*": "allow", "bash": "ask", "custom": "deny", "edit": "allow" },
        });
        let (encoded, _) = normalized(json!({ key: { "build": build } }));
        assert_eq!(
            encoded["agents"]["build"]["permissions"],
            json!([
                { "action": "edit", "resource": "*", "effect": "allow" },
                { "action": "read", "resource": "*", "effect": "allow" },
                { "action": "*", "resource": "*", "effect": "allow" },
                { "action": "shell", "resource": "*", "effect": "ask" },
                { "action": "custom", "resource": "*", "effect": "deny" },
            ])
        );
    }
}

#[test]
fn permission_resource_keys_redacted_from_diagnostics() {
    let (_, d) = normalized(
        json!({ "permission": { "bash": { "curl -H Authorization:Bearer TOPSECRET *": "bogus" } } }),
    );
    assert_eq!(
        d,
        vec![Diagnostic {
            kind: DiagnosticKind::Invalid,
            path: vec!["permission".into(), "bash".into(), "0".into()],
            message: "skipped malformed recognized value",
        }]
    );
    assert!(!serde_json::to_string(&d).unwrap().contains("TOPSECRET"));
}

#[test]
fn recovers_list_items() {
    let (encoded, d) = normalized(json!({
        "skills": { "paths": ["./skills", 1], "urls": [false, "https://example.com/skills"] },
        "instructions": ["one", 2, "three"],
        "permissions": [
            { "action": "read", "resource": "*", "effect": "allow" },
            { "action": "read", "resource": "*", "effect": "invalid" },
        ],
    }));
    assert_eq!(
        encoded["skills"],
        json!(["./skills", "https://example.com/skills"])
    );
    assert_eq!(encoded["instructions"], json!(["one", "three"]));
    assert_eq!(
        encoded["permissions"],
        json!([{ "action": "read", "resource": "*", "effect": "allow" }])
    );
    assert_eq!(paths(&d, DiagnosticKind::Invalid).len(), 4);
}

#[test]
fn omits_malformed_collection_roots() {
    let (encoded, d) = normalized(json!({
        "commands": [], "providers": "invalid", "references": false, "agents": 1, "permissions": {}, "instructions": {},
    }));
    assert_eq!(encoded, json!({}));
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[
            &["references"],
            &["commands"],
            &["agents"],
            &["providers"],
            &["permissions"],
            &["instructions"]
        ])
    );
}

#[test]
fn formatter_and_lsp_maps() {
    let (encoded, d) = normalized(json!({
        "formatter": { "prettier": { "command": [1] } },
        "lsp": { "typescript": { "command": [1] } },
    }));
    assert!(encoded.get("formatter").is_none());
    assert!(encoded.get("lsp").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["formatter", "prettier"], &["lsp", "typescript"]])
    );
    let (encoded, _) = normalized(json!({ "formatter": {}, "lsp": {} }));
    assert_eq!(encoded["formatter"], json!({}));
    assert_eq!(encoded["lsp"], json!({}));
    let (encoded, _) = normalized(
        json!({ "lsp": { "ts": { "disabled": true, "command": ["x"] } }, "formatter": true }),
    );
    assert_eq!(encoded["lsp"], json!({ "ts": { "disabled": true } }));
    assert_eq!(encoded["formatter"], json!(true));
}

#[test]
fn combines_legacy_and_native_mcp() {
    let (encoded, d) = normalized(json!({
        "experimental": { "mcp_timeout": 5000 },
        "mcp": {
            "legacy": { "type": "local", "command": ["legacy"] },
            "duplicate": { "type": "remote", "url": "https://legacy.example.com" },
            "servers": {
                "native": { "type": "local", "command": ["native"] },
                "duplicate": { "type": "remote", "url": "https://native.example.com" },
                "invalid": { "type": "local", "command": [1] },
            },
            "timeout": { "startup": 1000, "catalog": 6000 },
        },
    }));
    assert_eq!(
        encoded["mcp"],
        json!({
            "timeout": { "catalog": 6000, "execution": 5000, "startup": 1000 },
            "servers": {
                "legacy": { "type": "local", "command": ["legacy"] },
                "duplicate": { "type": "remote", "url": "https://native.example.com" },
                "native": { "type": "local", "command": ["native"] },
            },
        })
    );
    let has = |kind, path: &str| d.iter().any(|x| x.kind == kind && x.path.join(".") == path);
    assert!(has(DiagnosticKind::Conflict, "mcp.servers.duplicate"));
    assert!(has(DiagnosticKind::Conflict, "mcp.timeout.catalog"));
    assert!(has(DiagnosticKind::Invalid, "mcp.servers.invalid"));
}

#[test]
fn raw_mcp_discriminators_for_reserved_names() {
    let (encoded, _) = normalized(json!({ "mcp": {
        "servers": { "type": "local", "command": ["reserved-servers"] },
        "timeout": { "type": "remote", "url": "https://reserved.example.com" },
    }}));
    assert_eq!(
        encoded["mcp"]["servers"],
        json!({
            "servers": { "type": "local", "command": ["reserved-servers"] },
            "timeout": { "type": "remote", "url": "https://reserved.example.com" },
        })
    );
    let (encoded, d) = normalized(
        json!({ "mcp": { "servers": { "enabled": true }, "timeout": { "enabled": false } } }),
    );
    assert!(encoded.get("mcp").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Unsupported),
        pv(&[&["mcp", "servers"], &["mcp", "timeout"]])
    );
}

#[test]
fn legacy_mcp_mapping() {
    let (encoded, _) = normalized(json!({ "mcp": {
        "remote": { "type": "remote", "url": "https://x", "enabled": false, "timeout": 10,
                    "oauth": { "clientId": "id", "callbackPort": 1234 } },
        "nooauth": { "type": "remote", "url": "https://y", "oauth": false },
    }}));
    assert_eq!(
        serde_json::to_string(&encoded["mcp"]["servers"]).unwrap(),
        r#"{"remote":{"type":"remote","url":"https://x","oauth":{"client_id":"id","callback_port":1234},"disabled":true,"timeout":{"startup":10,"catalog":10,"execution":10}},"nooauth":{"type":"remote","url":"https://y","oauth":false}}"#
    );
}

#[test]
fn mcp_timeout_schema_order_and_recovery() {
    let (encoded, d) = normalized(
        json!({ "mcp": { "timeout": { "execution": 3000, "startup": "invalid", "catalog": 2000 } } }),
    );
    assert_eq!(
        serde_json::to_string(&encoded["mcp"]).unwrap(),
        r#"{"timeout":{"catalog":2000,"execution":3000}}"#
    );
    assert_eq!(
        d.iter()
            .map(|x| (x.kind, x.path.clone()))
            .collect::<Vec<_>>(),
        vec![(
            DiagnosticKind::Invalid,
            pv(&[&["mcp", "timeout", "startup"]])[0].clone()
        )]
    );
    assert!(
        normalized(json!({ "mcp": { "timeout": {} } }))
            .0
            .get("mcp")
            .is_none()
    );
    let (encoded, d) = normalized(json!({ "mcp": { "timeout": { "unknown": 1000 } } }));
    assert!(encoded.get("mcp").is_none());
    assert_eq!(
        paths(&d, DiagnosticKind::Invalid),
        pv(&[&["mcp", "timeout"]])
    );
    assert_eq!(normalized(json!({ "mcp": {} })).0["mcp"], json!({}));
}
