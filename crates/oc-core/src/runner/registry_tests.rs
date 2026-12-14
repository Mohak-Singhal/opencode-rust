//! Tests for the tools a location registry exposes.

use super::*;
use crate::app::App;

/// v2.4.6: `opencode.session.interrupt` is exposed without requiring the experimental
/// full-Code-Mode bundle (`full_codemode` off by default in a release channel).
#[tokio::test]
async fn session_interrupt_is_registered_without_full_codemode() {
    let tmp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    for dir in ["data", "config", "cache", "state", "bin", "tmp", "work"] {
        let path = tmp.path().join(dir);
        std::fs::create_dir_all(&path).unwrap();
        match dir {
            "data" => global.data = path,
            "config" => global.config = path,
            "cache" => global.cache = path,
            "state" => global.state = path,
            "bin" => global.bin = path,
            "tmp" => global.tmp = path,
            _ => {}
        }
    }
    let work = tmp.path().join("work");
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = App::new(global, db, "2.4.6");
    let engine = Engine::new(app.clone(), &crate::services::default_services(&app));
    engine.install();
    let location = engine
        .location(&work.to_string_lossy())
        .await
        .expect("location loads");
    assert!(
        !oc_config::flag::enabled(&location.entries, "full_codemode"),
        "fixture runs a release-channel default config"
    );
    let mcp = engine.mcp(&location).await;
    let registry = engine.base_registry(&location, &mcp).await;
    assert!(
        registry
            .list()
            .iter()
            .any(|(_, tool)| tool.name() == "interrupt"),
        "opencode.session.interrupt is registered without full_codemode: {:?}",
        registry
            .list()
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    );
}
