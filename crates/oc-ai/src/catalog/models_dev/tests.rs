//! Unit tests for the models.dev catalog: decoding, normalization and the service.

use super::*;

/// Only a tested `true` on the selected API turns the update flags on (upstream
/// `models-dev.ts` route compatibility): azure's responses API declares effort updates,
/// minimax's messages API declares system updates.
#[test]
fn bundled_compatibility_carries_tested_update_capabilities() {
    let snapshots = bundled();
    let compat = |pid: &str, mid: &str| {
        snapshots
            .iter()
            .find(|snapshot| snapshot.info.id == pid)
            .and_then(|snapshot| snapshot.models.iter().find(|m| m.id == mid))
            .and_then(|m| m.compatibility.clone())
            .unwrap_or_else(|| panic!("{pid}/{mid} compatibility"))
    };
    assert_eq!(
        compat("azure", "gpt-6.1-sol").supports_effort_updates,
        Some(true)
    );
    assert_eq!(
        compat("novita-ai", "qwen/qwen3.8-flash").supports_system_updates,
        Some(true)
    );
}

/// The bundled snapshot's voices are exactly the realtime models that answer in speech and call tools:
/// first API named, deprecated and translation/streaming models left out (upstream `models-dev.ts`).
#[test]
fn bundled_voices_are_the_speaking_realtime_models_by_api() {
    let snapshots = bundled();
    let voices = |id: &str, api: &str| -> Vec<String> {
        snapshots
            .iter()
            .find(|snapshot| snapshot.info.id == id)
            .unwrap_or_else(|| panic!("{id} in bundled snapshot"))
            .voices
            .iter()
            .filter(|voice| voice.api == api)
            .map(|voice| voice.id.clone())
            .collect()
    };
    assert_eq!(voices("openai", "live"), ["gpt-live-1.1", "gpt-live-1.2"]);
    assert_eq!(
        voices("openai", "realtime"),
        [
            "gpt-realtime-1.5",
            "gpt-realtime-2.1",
            "gpt-realtime-2.1-mini"
        ]
    );
    assert_eq!(voices("xai", "realtime"), ["grok-voice-3.0"]);
    assert_eq!(
        voices("google", "bidi-generate-content"),
        [
            "gemini-3.1-flash-live-preview",
            "gemini-4-live",
            "gemini-2.5-flash-native-audio-preview-12-2025",
            "gemini-3.8-live-extended-thinking",
            "gemini-live-1",
            "gemini-3.8-live",
        ]
    );
}

/// The bundled snapshot must carry the free models users select explicitly by
/// name: `muse-ember-1.1-free` (released 2026-12-08) was missing from the
/// imported snapshot, so every fresh install failed its first explicit-model
/// session with `Model unavailable` until a background fetch rebuilt the
/// catalog. Regenerate `assets/models-dev/snapshot.txt` from models.dev when
/// this fails for a newly released model.
#[test]
fn bundled_snapshot_has_muse_ember_free() {
    let snapshots = filter_snapshots(&bundled());
    let snapshot = snapshots
        .iter()
        .find(|s| s.info.id == "opencode")
        .expect("opencode provider in bundled snapshot");
    let model = snapshot
        .models
        .iter()
        .find(|m| m.id == "muse-ember-1.1-free")
        .expect("muse-ember-1.1-free in bundled opencode models");
    assert!(
        model.has_package(),
        "muse-ember-1.1-free must have a loadable package"
    );
}

/// Phase 6 (v2.6.3 parity): the upstream bundled snapshot carries a `respan`
/// provider (24 chat models, `RESPAN_API_KEY`, openai-compatible) and a
/// `gpt-6.3-astra` chat model under `opencode`, `openai`, `openai-chatgpt` and
/// `openai-codex`; the Rust snapshot previously had neither, so model
/// discovery/selection for them failed until a background fetch.
#[test]
fn bundled_snapshot_has_respan_and_gpt_6_3_astra() {
    let snapshots = filter_snapshots(&bundled());
    // A model whose API package matches its provider default carries `package: None`
    // (the provider's package applies instead), so loadability uses the effective package.
    let loadable = |s: &Snapshot, m: &ModelInfo| {
        let effective = m.package.as_deref().unwrap_or(s.info.package.as_str());
        crate::catalog::types::CATALOG_PACKAGES.contains(&effective)
    };
    let has = |pid: &str, mid: &str| {
        let s = snapshots
            .iter()
            .find(|s| s.info.id == pid)
            .unwrap_or_else(|| panic!("{pid} in bundled snapshot"));
        s.models.iter().any(|m| m.id == mid && loadable(s, m))
    };
    assert!(
        has("respan", "gpt-6.1-terra"),
        "respan/gpt-6.1-terra loadable"
    );
    assert_eq!(
        snapshots.iter().find(|s| s.info.id == "respan").map(|s| s
            .models
            .iter()
            .filter(|m| loadable(s, m))
            .count()),
        Some(24)
    );
    for pid in ["opencode", "openai"] {
        assert!(has(pid, "gpt-6.3-astra"), "{pid}/gpt-6.3-astra loadable");
    }
    // `openai-chatgpt`/`openai-codex` are subscription-only providers: normalization folds
    // their model lists into the `openai` snapshot's subscriptions instead of standing alone.
    for pid in ["openai-chatgpt", "openai-codex"] {
        let ids = Snapshot::subscription(&snapshots, pid)
            .unwrap_or_else(|| panic!("{pid} subscription list"));
        assert!(
            ids.iter().any(|id| id == "gpt-6.3-astra"),
            "{pid} subscription includes gpt-6.3-astra"
        );
    }
    // The DeepInfra image edit and OpenAI decision models name the entrypoints
    // added in Phase 6; both packages must now be loadable from the catalog.
    assert!(has("deepinfra", "PrunaAI/p-image-Edit"));
    assert!(has("openai", "gpt-6-luna"));
}

/// Streaming normalization must produce exactly the DOM path's snapshots on
/// the full bundled catalog (providers, model ids, packages, statuses, and
/// the openai subscription list), for both recommended settings.
#[test]
fn streaming_normalize_matches_dom_on_bundled_snapshot() {
    let catalog = decode_catalog(SNAPSHOT).unwrap();
    for recommended in [false, true] {
        let dom = normalize_with_options(&catalog, recommended, false);
        let streamed = normalize_streaming(SNAPSHOT, recommended, false).unwrap();
        type Projected = Vec<(
            String,
            Vec<(String, Option<String>, String, bool)>,
            Option<usize>,
        )>;
        let project = |snaps: &[Snapshot]| -> Projected {
            snaps
                .iter()
                .map(|s| {
                    (
                        s.info.id.clone(),
                        s.models
                            .iter()
                            .map(|m| {
                                (
                                    m.id.clone(),
                                    m.package.clone(),
                                    format!("{:?}", m.status),
                                    m.enabled,
                                )
                            })
                            .collect(),
                        s.subscriptions
                            .as_ref()
                            .map(|map| map.values().map(|v| v.len()).sum()),
                    )
                })
                .collect()
        };
        assert_eq!(
            project(&streamed),
            project(&dom),
            "recommended={recommended}"
        );
    }
}

/// OpenCode 2.4.6 removed the `recommended_api` flag and applies each model's
/// recommended API unconditionally, so the canonical `bundled()` catalog must be the
/// recommended one, and it must differ from the first-API catalog for the models whose
/// recommended API is not the first one listed.
#[test]
fn canonical_catalog_applies_recommended_api() {
    let catalog = decode_catalog(SNAPSHOT).unwrap();
    let first_api = normalize_with_options(&catalog, false, false);
    let recommended = normalize_with_options(&catalog, true, false);
    type Projected = Vec<(String, Vec<(String, Option<String>)>)>;
    let project = |snaps: &[Snapshot]| -> Projected {
        snaps
            .iter()
            .map(|s| {
                (
                    s.info.id.clone(),
                    s.models
                        .iter()
                        .map(|m| (m.id.clone(), m.package.clone()))
                        .collect(),
                )
            })
            .collect()
    };
    assert_ne!(
        project(&first_api),
        project(&recommended),
        "recommended routing must differ from first-API routing for some model"
    );
    assert_eq!(
        project(bundled().as_ref()),
        project(&recommended),
        "the canonical catalog must be the recommended one (2.4.6 parity)"
    );
}
