//! Unit tests for `provider_plugins::local`.

use super::discovery::{decode, lmstudio_response, model, vllm_response};
use super::*;
use serde_json::json;

#[test]
fn origin_override() {
    let defaults = default_origins(None);
    assert_eq!(defaults[2].as_deref(), Some("http://127.0.0.1:8000"));
    assert_eq!(
        default_origins(Some("http://127.0.0.1:9")),
        [
            Some("http://127.0.0.1:9".to_string()),
            Some("http://127.0.0.1:9".into()),
            Some("http://127.0.0.1:9".into())
        ]
    );
    assert_eq!(default_origins(Some("off")), [None, None, None]);
    let mixed = default_origins(Some("vllm=off, ollama=http://127.0.0.1:7"));
    assert_eq!(
        mixed,
        [
            Some("http://127.0.0.1:1234".to_string()),
            Some("http://127.0.0.1:7".into()),
            None
        ]
    );
}

#[test]
fn decodes_like_the_schemas() {
    // Excess keys are dropped, a wrong type anywhere fails the whole answer.
    let ok = json!({"models": [{"type": "llm", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 4096, "extra": 1}]});
    let decoded = decode(&lmstudio_response(), &ok).unwrap();
    assert_eq!(
        decoded,
        json!({"models": [{"type": "llm", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 4096}]})
    );
    // Any type decodes (only `llm` and `decision` are kept); a decision model's context may be null.
    let other = json!({"models": [{"type": "vision", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": null, "has_vision_adapter": true}]});
    assert!(decode(&lmstudio_response(), &other).is_ok());
    let bad = json!({"models": [{"type": 1, "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 1}]});
    assert!(decode(&lmstudio_response(), &bad).is_err());
    let missing = json!({"models": [{"type": "llm", "key": "k", "display_name": "K", "loaded_instances": []}]});
    assert!(decode(&lmstudio_response(), &missing).is_err());
    let fraction = json!({"models": [{"type": "llm", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 1.5}]});
    assert!(decode(&lmstudio_response(), &fraction).is_err());
    // Optional keys may be absent, not null; `NullOr` keys must be present.
    let null_caps = json!({"models": [{"type": "llm", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 1, "capabilities": null}]});
    assert!(decode(&lmstudio_response(), &null_caps).is_err());
    assert!(
        decode(
            &vllm_response(),
            &json!({"data": [{"id": "a", "owned_by": "vllm"}]})
        )
        .is_err()
    );
    assert!(
        decode(
            &vllm_response(),
            &json!({"data": [{"id": "a", "owned_by": "vllm", "max_model_len": null}]})
        )
        .is_ok()
    );
}

#[test]
fn maps_models() {
    let lm = json!({"type": "llm", "key": "g", "display_name": "", "architecture": null, "loaded_instances": [{"config": {"context_length": 32768}}, {"config": {"context_length": 16384}}], "max_context_length": 262144, "capabilities": {"vision": true, "trained_for_tool_use": false}});
    assert_eq!(
        model(Kind::LmStudio, &lm),
        LocalModel {
            id: "g".into(),
            name: Some("g".into()),
            family: None,
            tools: Some(false),
            vision: Some(true),
            context: Some(16384.0),
            decision: false
        }
    );
    let ollama = json!({"name": "gemma3:4b", "model": "gemma3:4b", "details": {"family": "gemma3"}, "show": {"capabilities": ["completion", "tools", "vision"], "model_info": {"general.architecture": "gemma3", "gemma3.context_length": 131072}}});
    assert_eq!(
        model(Kind::Ollama, &ollama),
        LocalModel {
            id: "gemma3:4b".into(),
            name: Some("gemma3:4b".into()),
            family: Some("gemma3".into()),
            tools: Some(true),
            vision: Some(true),
            context: Some(131072.0),
            decision: false
        }
    );
    // provider-lmstudio.test.ts: a decision model with an unknown context and a vision adapter.
    let decision = json!({"type": "decision", "key": "clef-flash", "display_name": "Clef Flash", "loaded_instances": [], "max_context_length": null, "has_vision_adapter": true});
    assert_eq!(
        model(Kind::LmStudio, &decision),
        LocalModel {
            id: "clef-flash".into(),
            name: Some("Clef Flash".into()),
            vision: Some(true),
            decision: true,
            ..Default::default()
        }
    );
    let stated = json!({"type": "llm", "key": "k", "display_name": "K", "loaded_instances": [], "max_context_length": 8, "capabilities": {"vision": false, "trained_for_tool_use": true}, "has_vision_adapter": true});
    assert_eq!(model(Kind::LmStudio, &stated).vision, Some(false));
    let vllm = json!({"id": "Qwen/Qwen3-Coder", "owned_by": "vllm", "max_model_len": null});
    assert_eq!(
        model(Kind::Vllm, &vllm),
        LocalModel {
            id: "Qwen/Qwen3-Coder".into(),
            ..Default::default()
        }
    );
}

#[test]
fn bundled_local_env_matches_bundled_snapshot() {
    let snapshots = oc_ai::catalog::models_dev::bundled();
    for kind in Kind::ALL {
        let id = kind.provider_id();
        let expected: Vec<&str> = snapshots
            .iter()
            .find(|s| s.info.id == id)
            .map(|s| s.environment.iter().map(String::as_str).collect())
            .unwrap_or_default();
        assert_eq!(
            super::bundled_local_env(kind),
            expected.as_slice(),
            "bundled env fallback drifted for {id}"
        );
    }
}
