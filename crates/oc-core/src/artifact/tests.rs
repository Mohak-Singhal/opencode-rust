//! Unit tests for `artifact`.
use super::bundle::detect_file_mime;
use super::files::inline_files;
use super::publish::{PublishCall, require_support};
use super::store::{delete_row, insert_row, list_rows, update_row};
use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

mod more;
mod more2;
// ---- test service scaffolding -----------------------------------------------------------
struct TestSetup {
    _tmp: tempfile::TempDir,
    app: Arc<App>,
    location: Location,
}

async fn setup(enabled: bool) -> TestSetup {
    let tmp = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.data = tmp.path().join("data");
    global.config = tmp.path().join("config");
    global.cache = tmp.path().join("cache");
    global.state = tmp.path().join("state");
    global.bin = tmp.path().join("bin");
    global.tmp = tmp.path().join("tmp");
    for dir in [
        &global.data,
        &global.config,
        &global.cache,
        &global.state,
        &global.bin,
        &global.tmp,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let db = oc_storage::Database::open(&global.data.join("opencode.db"), &global.data).unwrap();
    let app = App::new(global, db, "test");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    if enabled {
        std::fs::write(
            work.join("opencode.json"),
            r#"{"experimental":{"artifacts":true}}"#,
        )
        .unwrap();
    }
    let location = Location::load(&app.global, &app.bus, &work).await.unwrap();
    TestSetup {
        _tmp: tmp,
        app,
        location,
    }
}

fn files(pairs: &[(&str, &str)]) -> Files {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.as_bytes().to_vec()))
        .collect()
}

fn test_row(provider: &str) -> Row {
    Row {
        id: "art_test000000000000000001".into(),
        project_id: "prj_test".into(),
        session_id: None,
        directory: "/tmp/work".into(),
        provider: provider.into(),
        title: "Test".into(),
        entry: "index.html".into(),
        url: "https://example.test/".into(),
        visibility: Some("local".into()),
        destination: Some("local".into()),
        manifest: Manifest::default(),
        receipt: None,
        created: 100,
        updated: 200,
    }
}
