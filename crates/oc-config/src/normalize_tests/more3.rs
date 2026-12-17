use super::*;

#[test]
fn decodes_v1_permissions_in_source_order() {
    use crate::legacy::{PermissionRuleV1::*, decode_permission};
    assert_eq!(
        decode_permission(&json!({ "*": "allow", "custom": "deny", "bash": { "git *": "ask", "*": "deny" }, "edit": "deny" })).unwrap(),
        vec![
            ("*".to_string(), Action("allow".into())),
            ("custom".to_string(), Action("deny".into())),
            ("bash".to_string(), Entries(vec![("git *".into(), "ask".into()), ("*".into(), "deny".into())])),
            ("edit".to_string(), Action("deny".into())),
        ]
    );
    assert_eq!(
        decode_permission(&json!("ask")).unwrap(),
        vec![("*".to_string(), Action("ask".into()))]
    );
    for invalid in [
        json!(["allow"]),
        json!({ "bash": ["allow"] }),
        json!({ "question": { "*": "allow" } }),
        json!({ "read": null }),
    ] {
        assert!(decode_permission(&invalid).is_none(), "{invalid}");
    }
}

#[test]
fn migrates_v1_scalars() {
    assert_eq!(
        migrate_v1(json!({ "experimental": { "subagent_depth": 2 } }))
            .experimental
            .unwrap()
            .subagent_depth,
        Some(2)
    );
    use crate::schema::UpdatePolicy::*;
    assert_eq!(
        migrate_v1(json!({ "autoupdate": false })).update,
        Some(Disable)
    );
    assert_eq!(
        migrate_v1(json!({ "autoupdate": "notify" })).update,
        Some(Notify)
    );
    assert_eq!(migrate_v1(json!({ "autoupdate": true })).update, Some(Auto));
    assert_eq!(migrate_v1(json!({})).update, None);
    assert_eq!(
        normalize(&json!({ "update": "auto" })),
        NormalizeResult::Normalized {
            encoded: json!({ "update": "auto" }),
            diagnostics: vec![]
        }
    );
}

#[test]
fn migrates_v1_provider_lists_to_policies() {
    let e = normalized(
        json!({ "enabled_providers": ["anthropic", "openai"], "disabled_providers": ["openai"] }),
    )
    .0;
    assert_eq!(
        e["policies"],
        json!([
            { "action": "provider.use", "resource": "*", "effect": "deny" },
            { "action": "provider.use", "resource": "anthropic", "effect": "allow" },
            { "action": "provider.use", "resource": "openai", "effect": "allow" },
            { "action": "provider.use", "resource": "openai", "effect": "deny" },
        ])
    );
}

#[test]
fn migrates_v1_provider_setup_options_into_aisdk_settings() {
    let e = normalized(json!({ "provider": { "bedrock": {
        "npm": "@ai-sdk/amazon-bedrock",
        "models": { "claude": { "provider": { "npm": "@ai-sdk/anthropic" } } },
        "options": { "headers": { "x-test": "1" }, "body": { "trace": true }, "region": "us-east-1", "profile": "dev" },
    }}}))
    .0;
    let b = &e["providers"]["bedrock"];
    assert_eq!(b["package"], json!("aisdk:@ai-sdk/amazon-bedrock"));
    assert_eq!(
        b["models"]["claude"]["package"],
        json!("aisdk:@ai-sdk/anthropic")
    );
    assert_eq!(
        b["settings"],
        json!({ "region": "us-east-1", "profile": "dev" })
    );
    assert_eq!(b["headers"], json!({ "x-test": "1" }));
    assert_eq!(b["body"], json!({ "trace": true }));
}

#[test]
fn renames_old_provider_ids_while_migrating() {
    let e = normalized(json!({
        "model": "azure-cognitive-services/deployment",
        "enabled_providers": ["google-vertex-anthropic"],
        "disabled_providers": ["azure-cognitive-services"],
        "agent": { "reviewer": { "model": "google-vertex-anthropic/claude-sonnet" } },
        "command": { "review": { "template": "Review", "model": "azure-cognitive-services/deployment" } },
        "provider": {
            "azure-cognitive-services": { "npm": "@ai-sdk/azure", "env": ["AZURE_COGNITIVE_SERVICES_RESOURCE_NAME", "AZURE_COGNITIVE_SERVICES_API_KEY"], "models": { "deployment": {} } },
            "google-vertex-anthropic": { "npm": "@ai-sdk/google-vertex/anthropic", "options": { "project": "test-project", "location": "us-central1" }, "models": { "claude-sonnet": {} } },
        },
    }))
    .0;
    assert_eq!(
        e["model"],
        json!({ "providerID": "azure", "model": "deployment" })
    );
    assert_eq!(
        e["agents"]["reviewer"]["model"],
        json!({ "providerID": "google-vertex", "model": "claude-sonnet" })
    );
    assert_eq!(
        e["commands"]["review"]["model"],
        json!({ "providerID": "azure", "model": "deployment" })
    );
    assert_eq!(
        e["policies"],
        json!([
            { "action": "provider.use", "resource": "*", "effect": "deny" },
            { "action": "provider.use", "resource": "google-vertex", "effect": "allow" },
            { "action": "provider.use", "resource": "azure", "effect": "deny" },
        ])
    );
    assert_eq!(
        e["providers"]["azure"]["env"],
        json!(["AZURE_COGNITIVE_SERVICES_API_KEY"])
    );
    assert_eq!(
        e["providers"]["azure"]["package"],
        json!("aisdk:@ai-sdk/azure")
    );
    assert!(e["providers"].get("azure-cognitive-services").is_none());
    let gv = &e["providers"]["google-vertex"];
    assert_eq!(
        gv["settings"],
        json!({ "project": "test-project", "location": "us-central1" })
    );
    assert_eq!(
        gv["models"]["claude-sonnet"]["package"],
        json!("aisdk:@ai-sdk/google-vertex/anthropic")
    );
    assert!(gv.get("package").is_none());
    assert!(e["providers"].get("google-vertex-anthropic").is_none());
}

#[test]
fn ignores_old_provider_ids_when_current_configured() {
    let e = normalized(json!({ "provider": {
        "azure": { "models": { "current": {} } },
        "azure-cognitive-services": { "models": { "legacy": {} } },
        "google-vertex": { "models": { "gemini": {} } },
        "google-vertex-anthropic": { "models": { "claude": {} } },
    }}))
    .0;
    assert_eq!(
        e["providers"]["azure"]["models"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        vec!["current"]
    );
    assert_eq!(
        e["providers"]["google-vertex"]["models"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        vec!["gemini"]
    );
}

#[test]
fn migrates_v1_interleaved_fields_to_compatibility() {
    let e = normalized(json!({ "provider": { "custom": { "models": {
        "object": { "interleaved": { "field": "vendor_reasoning" } },
        "string": { "interleaved": "reasoning_text" },
        "boolean": { "interleaved": true },
    }}}}))
    .0;
    let m = &e["providers"]["custom"]["models"];
    assert_eq!(
        m["object"]["compatibility"],
        json!({ "reasoningField": "vendor_reasoning" })
    );
    assert_eq!(
        m["string"]["compatibility"],
        json!({ "reasoningField": "reasoning_text" })
    );
    assert!(m["boolean"].get("compatibility").is_none());
}

#[test]
fn migrates_v1_command_configuration() {
    for subtask in [true, false] {
        let e = normalized(json!({ "command": { "review": {
            "template": "Review changes", "description": "Review code", "agent": "reviewer",
            "model": "anthropic/claude", "variant": "high", "subtask": subtask,
        }}}))
        .0;
        assert_eq!(
            e["commands"],
            json!({ "review": {
                "template": "Review changes", "description": "Review code", "agent": "reviewer",
                "model": { "providerID": "anthropic", "model": "claude", "variant": "high" }, "subagent": subtask,
            }})
        );
    }
}

#[test]
fn normalizes_renamed_permission_actions() {
    let e = normalized(json!({ "permission": { "task": "ask", "bash": { "git status": "allow", "*": "deny" }, "write": "deny", "apply_patch": "deny", "read": "allow" } })).0;
    assert_eq!(
        e["permissions"],
        json!([
            { "action": "subagent", "resource": "*", "effect": "ask" },
            { "action": "shell", "resource": "git status", "effect": "allow" },
            { "action": "shell", "resource": "*", "effect": "deny" },
            { "action": "edit", "resource": "*", "effect": "deny" },
            { "action": "edit", "resource": "*", "effect": "deny" },
            { "action": "read", "resource": "*", "effect": "allow" },
        ])
    );
}

#[test]
fn legacy_agent_options_exclude_schema_fields_and_name() {
    let agent = crate::legacy::decode_agent(&json!({
        "name": "reviewer", "model": "test/model", "variant": "high", "temperature": 0.5, "top_p": 0.9,
        "prompt": "Review carefully.", "tools": { "edit": false }, "disable": false, "description": "Reviews changes",
        "mode": "subagent", "hidden": true, "options": { "existing": true }, "color": "#112233", "steps": 10,
        "maxSteps": 20, "permission": { "read": "allow" }, "custom": "preserved",
    }))
    .unwrap();
    assert_eq!(
        Value::Object(agent.options),
        json!({ "existing": true, "custom": "preserved" })
    );
    assert_eq!(agent.steps, Some(10));
}

#[test]
fn migrates_the_legacy_set_cache_key_provider_option_into_provider_compatibility() {
    let (encoded, _) = normalized(json!({
        "provider": {
            "proxy": { "npm": "@ai-sdk/openai-compatible", "options": { "baseURL": "https://proxy.test/v1", "setCacheKey": true } },
            "openai": { "options": { "setCacheKey": false } },
            "untouched": { "options": { "baseURL": "https://untouched.test/v1" } }
        }
    }));
    let providers = &encoded["providers"];
    assert_eq!(
        providers["proxy"]["compatibility"],
        json!({ "supportsPromptCacheKey": true })
    );
    assert_eq!(
        providers["proxy"]["settings"],
        json!({ "baseURL": "https://proxy.test/v1" })
    );
    assert_eq!(
        providers["openai"]["compatibility"],
        json!({ "supportsPromptCacheKey": false })
    );
    assert!(providers["openai"]["settings"].get("setCacheKey").is_none());
    assert!(providers["untouched"].get("compatibility").is_none());
    // Schema order: compatibility follows package.
    let keys: Vec<&str> = providers["proxy"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["package", "compatibility", "settings"]);
}

#[test]
fn moves_openai_compatible_options_the_package_does_not_read_into_the_body() {
    use crate::legacy::compatible_model;
    let options = json!({
        "reasoningEffort": "high",
        "timeout": 1000,
        "allowed_openai_params": ["reasoning_effort"],
        "chat_template_kwargs": { "enable_thinking": true }
    });
    let (settings, body) = compatible_model(options.as_object().unwrap());
    assert_eq!(
        Value::Object(settings),
        json!({ "reasoningEffort": "high", "timeout": 1000 })
    );
    assert_eq!(
        body.map(Value::Object),
        Some(
            json!({ "allowed_openai_params": ["reasoning_effort"], "chat_template_kwargs": { "enable_thinking": true } })
        )
    );
    let (settings, body) =
        compatible_model(json!({ "reasoningEffort": "low" }).as_object().unwrap());
    assert_eq!(Value::Object(settings), json!({ "reasoningEffort": "low" }));
    assert_eq!(body, None);

    let (encoded, _) = normalized(json!({
        "provider": {
            "local": {
                "npm": "@ai-sdk/openai-compatible",
                "models": {
                    "qwen": {
                        "options": { "reasoningEffort": "high", "chat_template_kwargs": { "enable_thinking": true } },
                        "variants": { "fast": { "chat_template_kwargs": { "enable_thinking": false } } }
                    }
                }
            },
            "other": { "npm": "@ai-sdk/openai", "models": { "gpt": { "options": { "custom": 1 } } } }
        }
    }));
    let qwen = &encoded["providers"]["local"]["models"]["qwen"];
    assert_eq!(qwen["settings"], json!({ "reasoningEffort": "high" }));
    assert_eq!(
        qwen["body"],
        json!({ "chat_template_kwargs": { "enable_thinking": true } })
    );
    assert_eq!(
        qwen["variants"],
        json!([{ "id": "fast", "settings": {}, "body": { "chat_template_kwargs": { "enable_thinking": false } } }])
    );
    assert_eq!(
        encoded["providers"]["other"]["models"]["gpt"]["settings"],
        json!({ "custom": 1 })
    );
}

#[test]
fn keeps_built_in_provider_routes_native_when_migrating() {
    let (encoded, _) = normalized(json!({
        "provider": {
            "google-vertex": {
                "npm": "@opencode/ai/providers/google-vertex",
                "options": { "project": "my-project", "location": "europe-west4" },
                "models": { "chat": { "provider": { "npm": "@opencode-ai/ai/providers/google-vertex/mistral" } } }
            },
            "sdk": { "npm": "@ai-sdk/openai" }
        }
    }));
    assert_eq!(
        encoded["providers"]["google-vertex"],
        json!({
            "package": "@opencode/ai/providers/google-vertex",
            "settings": { "project": "my-project", "location": "europe-west4" },
            "models": { "chat": { "package": "@opencode/ai/providers/google-vertex/mistral" } }
        })
    );
    assert_eq!(
        encoded["providers"]["sdk"]["package"],
        "aisdk:@ai-sdk/openai"
    );
}

#[test]
fn accepts_the_2_1_provider_and_model_fields() {
    let input = json!({
        "providers": {
            "custom": {
                "package": "@opencode/ai/providers/openai-compatible",
                "compatibility": { "streamUsage": false, "cacheFormat": "anthropic", "supportsEffortUpdates": false },
                "settings": { "baseURL": "https://custom.test/v1", "encoding": "zstd" },
                "models": {
                    "m": {
                        "name": "M",
                        "releaseDate": "2026-02",
                        "settings": { "encoding": "gzip" },
                        "capabilities": { "temperature": false, "reasoning": { "supported": true, "effort": ["low"], "budget": { "min": 1024 } } }
                    },
                    "n": { "capabilities": { "reasoning": { "supported": false, "effort": ["ignored"] } } }
                }
            }
        }
    });
    let (encoded, d) = normalized(input);
    assert!(d.is_empty(), "{d:?}");
    let custom = &encoded["providers"]["custom"];
    // Model-version features are model-only and not accepted on the provider.
    assert_eq!(
        custom["compatibility"],
        json!({ "streamUsage": false, "cacheFormat": "anthropic" })
    );
    assert_eq!(
        custom["settings"],
        json!({ "encoding": "zstd", "baseURL": "https://custom.test/v1" })
    );
    assert_eq!(custom["models"]["m"]["releaseDate"], "2026-02");
    assert_eq!(
        custom["models"]["m"]["settings"],
        json!({ "encoding": "gzip" })
    );
    assert_eq!(
        custom["models"]["m"]["capabilities"],
        json!({ "temperature": false, "reasoning": { "supported": true, "effort": ["low"], "budget": { "min": 1024 } } })
    );
    assert_eq!(
        custom["models"]["n"]["capabilities"],
        json!({ "reasoning": { "supported": false } })
    );
    for invalid in [
        json!({ "providers": { "bad": { "models": { "m": { "releaseDate": "Feb 2026" } } } } }),
        json!({ "providers": { "bad": { "settings": { "encoding": "brotli" } } } }),
        json!({ "providers": { "bad": { "compatibility": { "cacheFormat": "openai" } } } }),
    ] {
        let (encoded, d) = normalized(invalid);
        assert!(encoded["providers"].get("bad").is_none());
        assert_eq!(
            paths(&d, DiagnosticKind::Invalid),
            pv(&[&["providers", "bad"]])
        );
    }
}

/// 2.3.0 provider and model fields: `settings.tls` (`Provider.Tls`, extra keys dropped, a wrong shape invalidates the
/// provider) after `encoding`, and `capabilities.freeform` after `tools` (`provider.test.ts`).
#[test]
fn v2_3_0_provider_tls_and_freeform() {
    let (encoded, d) = normalized(json!({ "providers": { "custom": {
        "settings": { "baseURL": "https://x", "tls": { "key": "K", "passphrase": "p", "cert": "C", "extra": 1 }, "encoding": "gzip" },
        "models": { "m": {
            "capabilities": { "freeform": ["lark", "text"], "tools": true, "temperature": false },
            "settings": { "tls": { "cert": "a", "key": "b" } },
        } },
    } } }));
    assert!(d.is_empty(), "{d:?}");
    let custom = &encoded["providers"]["custom"];
    assert_eq!(
        serde_json::to_string(&custom["settings"]).unwrap(),
        r#"{"encoding":"gzip","tls":{"cert":"C","key":"K","passphrase":"p"},"baseURL":"https://x"}"#
    );
    let m = &custom["models"]["m"];
    assert_eq!(
        serde_json::to_string(&m["capabilities"]).unwrap(),
        r#"{"tools":true,"freeform":["lark","text"],"temperature":false}"#
    );
    // `Model.Settings` has no `tls`: on a model it is just another provider option.
    assert_eq!(m["settings"], json!({ "tls": { "cert": "a", "key": "b" } }));
    // `[]` turns freeform off for a proxy that rejects it.
    let (encoded, d) = normalized(
        json!({ "providers": { "p": { "models": { "m": { "capabilities": { "freeform": [] } } } } } }),
    );
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(
        encoded["providers"]["p"]["models"]["m"]["capabilities"],
        json!({ "freeform": [] })
    );
    for invalid in [
        json!({ "providers": { "bad": { "settings": { "tls": { "cert": 1, "key": "k" } } } } }),
        json!({ "providers": { "bad": { "settings": { "tls": { "cert": "c" } } } } }),
        json!({ "providers": { "bad": { "settings": { "tls": "pem" } } } }),
        json!({ "providers": { "bad": { "settings": { "tls": { "cert": "c", "key": "k", "passphrase": 1 } } } } }),
        json!({ "providers": { "bad": { "models": { "m": { "capabilities": { "freeform": ["json"] } } } } } }),
        json!({ "providers": { "bad": { "models": { "m": { "capabilities": { "freeform": "text" } } } } } }),
    ] {
        let (encoded, d) = normalized(invalid.clone());
        assert!(encoded["providers"].get("bad").is_none(), "{invalid}");
        assert_eq!(
            paths(&d, DiagnosticKind::Invalid),
            pv(&[&["providers", "bad"]]),
            "{invalid}"
        );
    }
}
