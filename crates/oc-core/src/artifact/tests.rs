//! Unit tests for `artifact`.

use super::bundle::detect_file_mime;
use super::files::inline_files;
use super::publish::{PublishCall, require_support};
use super::store::{delete_row, insert_row, list_rows, update_row};
use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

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

// ---- pure helpers (pre-existing coverage) ------------------------------------------------

#[test]
fn normalizes_paths_like_upstream() {
    assert_eq!(normalize_path("./a/b.html").unwrap(), "a/b.html");
    assert_eq!(normalize_path("/x\\y.js").unwrap(), "x/y.js");
    assert_eq!(normalize_path("././/a").unwrap(), "a");
    assert_eq!(
        normalize_path("a/../b").unwrap_err().message(),
        "Artifact file path must stay relative: \"a/../b\""
    );
    assert_eq!(
        normalize_path("").unwrap_err().message(),
        "Invalid artifact file path: \"\""
    );
    assert_eq!(
        normalize_path("a//b").unwrap_err().message(),
        "Artifact file path must stay relative: \"a//b\""
    );
}

#[test]
fn resolves_entries() {
    let files = |names: &[&str]| {
        names
            .iter()
            .map(|n| (n.to_string(), vec![]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        resolve_entry(&files(&["a.css", "index.html"]), None).unwrap(),
        "index.html"
    );
    assert_eq!(
        resolve_entry(&files(&["index.md", "x"]), None).unwrap(),
        "index.md"
    );
    assert_eq!(
        resolve_entry(&files(&["only.txt"]), None).unwrap(),
        "only.txt"
    );
    assert_eq!(
        resolve_entry(&files(&["a", "b"]), None)
            .unwrap_err()
            .message(),
        "Include \"index.html\" or \"index.md\", or specify \"entry\" when publishing multiple files"
    );
    assert_eq!(
        resolve_entry(&files(&["a"]), Some("./b"))
            .unwrap_err()
            .message(),
        "Entry file not found in files: b"
    );
}

#[test]
fn orders_keys_like_js_objects() {
    let entries = js_entries(vec![
        ("b".to_string(), 1),
        ("2".to_string(), 2),
        ("a".to_string(), 3),
        ("1".to_string(), 4),
        ("b".to_string(), 5),
    ]);
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["1", "2", "b", "a"]);
    assert_eq!(entries[2].1, 5);
}

#[test]
fn describes_create_with_other_providers() {
    let mut providers = Providers::default();
    providers.list.push(Provider {
        id: "pages".into(),
        name: "Pages".into(),
        capabilities: vec!["static".into(), "server-code".into()],
        audiences: vec!["public".into()],
        default_audience: "public".into(),
        prompt: "Pages prompt.".into(),
        handles: None,
    });
    let expected_tail = "Without artifact.json, every file is served as is. With it, only the assets folder is public: {\"assets\": \"dist\", \"spa\": true, \"server\": \"server.js\", \"bindings\": [{\"name\": \"DB\", \"kind\": \"sqlite\" | \"kv\" | \"blob\", \"migrations\": [\"migrations\"]}], \"crons\": [{\"schedule\": \"0 * * * *\", \"path\": \"/tasks/hourly\"}]}. Every key is optional, but name assets, server, or both, and keep them, migrations and artifact.json apart. A provider refuses what its capabilities lack.";
    assert_eq!(
        create_description(&providers),
        format!(
            "Publish a new artifact to the default artifact provider or a named override.\nDefault provider (local [static; local]): Artifacts are served as HTML by this OpenCode server under a path of its own, so link assets relatively (./app.js, Vite's base: './'). Only people who can reach this server can open them.\nOther active providers (pass provider to override): pages [static, server-code; public].\n{expected_tail}"
        )
    );
    providers.selection = Some("pages".into());
    assert!(
        create_description(&providers)
            .contains("Default provider (pages [static, server-code; public]): Pages prompt.")
    );
    assert!(
        create_description(&providers)
            .contains("Other active providers (pass provider to override): local [static; local].")
    );
}

#[test]
fn mime_of_local_files() {
    assert_eq!(
        detect_file_mime("index.html", b"<p>"),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        detect_file_mime("app.js", b""),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        detect_file_mime("data.json", b"{}"),
        "application/json; charset=utf-8"
    );
    assert_eq!(detect_file_mime("a.png", b""), "image/png");
    assert_eq!(detect_file_mime("noext", b"hello"), "text/plain");
}

// ---- manifest bundle ----------------------------------------------------------------------

#[test]
fn artifact_manifest_bundle_splits_assets_and_server_files() {
    let files = files(&[
        (
            "artifact.json",
            r#"{"assets":"public","server":"server.js","bindings":[{"name":"DB","kind":"sqlite","migrations":["migrations"]}]}"#,
        ),
        ("public/index.html", "<h1>App</h1>"),
        ("server.js", "export default {}"),
        (
            "migrations/0001_init.sql",
            "CREATE TABLE note (id integer);",
        ),
        ("src/app.ts", "// stays"),
    ]);
    let bundle = read_bundle(&files, None, None).unwrap();
    assert_eq!(bundle.entry, "index.html");
    assert_eq!(bundle.manifest.assets.as_deref(), Some("public"));
    assert_eq!(bundle.manifest.server.as_deref(), Some("server.js"));
    assert_eq!(
        bundle
            .assets
            .iter()
            .map(|(p, _, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["index.html"]
    );
    let mut server_paths: Vec<&str> = bundle
        .server_files
        .iter()
        .map(|(p, _)| p.as_str())
        .collect();
    server_paths.sort();
    assert_eq!(server_paths, ["migrations/0001_init.sql", "server.js"]);
    assert_eq!(bundle.needs, ["static", "server-code", "sqlite"]);
    // The snapshot keeps the published layout only: manifest, assets, server files.
    let mut published: Vec<&str> = bundle.published.iter().map(|(p, _)| p.as_str()).collect();
    published.sort();
    assert_eq!(
        published,
        [
            "artifact.json",
            "migrations/0001_init.sql",
            "public/index.html",
            "server.js"
        ]
    );
}

#[test]
fn artifact_manifest_bundle_refusals() {
    let overlap = files(&[
        (
            "artifact.json",
            r#"{"assets":"dist","server":"dist/server.js"}"#,
        ),
        ("dist/index.html", "x"),
        ("dist/server.js", "y"),
    ]);
    assert!(
        read_bundle(&overlap, None, None)
            .unwrap_err()
            .message()
            .contains("overlap")
    );
    let unserved = files(&[
        (
            "artifact.json",
            r#"{"assets":"public","bindings":[{"name":"DB","kind":"kv"}]}"#,
        ),
        ("public/index.html", ""),
    ]);
    assert_eq!(
        read_bundle(&unserved, None, None).unwrap_err().message(),
        "artifact.json's bindings and crons need a server bundle"
    );
    let unmigrated = files(&[
        (
            "artifact.json",
            r#"{"server":"server.js","bindings":[{"name":"DB","kind":"sqlite","migrations":["migrations"]}]}"#,
        ),
        ("server.js", "export default {}"),
    ]);
    assert_eq!(
        read_bundle(&unmigrated, None, None).unwrap_err().message(),
        "artifact.json's migrations folder migrations has no files"
    );
    let nameless = files(&[("artifact.json", r#"{"spa":true}"#), ("index.html", "")]);
    assert!(matches!(
        read_bundle(&nameless, None, None).unwrap_err(),
        Error::Invalid { .. }
    ));
    let spa = files(&[
        ("artifact.json", r#"{"assets":"dist","spa":true}"#),
        ("dist/app.js", ""),
    ]);
    assert_eq!(
        read_bundle(&spa, None, None).unwrap_err().message(),
        "A single-page app needs dist/index.html"
    );
    let empty_assets = files(&[
        ("artifact.json", r#"{"assets":"dist"}"#),
        ("index.html", ""),
    ]);
    assert_eq!(
        read_bundle(&empty_assets, None, None)
            .unwrap_err()
            .message(),
        "artifact.json's assets folder dist has no files"
    );
}

#[test]
fn artifact_flat_bundle_needs_only_static() {
    let bundle = read_bundle(&files(&[("index.html", "x")]), None, None).unwrap();
    assert_eq!(bundle.entry, "index.html");
    assert_eq!(bundle.needs, ["static"]);
    assert_eq!(bundle.manifest.assets, None);
    let spa_bundle = read_bundle(
        &files(&[
            ("artifact.json", r#"{"assets":"dist","spa":true}"#),
            ("dist/index.html", "x"),
        ]),
        None,
        None,
    )
    .unwrap();
    assert_eq!(spa_bundle.needs, ["static", "spa"]);
    assert_eq!(spa_bundle.entry, "index.html");
}

// ---- support / destination ------------------------------------------------------------------

#[test]
fn artifact_local_refuses_spa_and_public_audience() {
    let registry = Providers::default();
    let local = registry.get(LOCAL).unwrap().clone();
    let spa = read_bundle(
        &files(&[
            ("artifact.json", r#"{"assets":"dist","spa":true}"#),
            ("dist/index.html", ""),
        ]),
        None,
        None,
    )
    .unwrap();
    let error = require_support(&registry, &local, &spa.needs, "local", None).unwrap_err();
    assert_eq!(
        error.message(),
        "Provider local can't publish this artifact: it doesn't support spa. No active provider can."
    );
    let error = require_support(
        &registry,
        &local,
        &["static".into()],
        "public",
        Some("public"),
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("it doesn't support public artifacts. No active provider can.")
    );
    let mut registry = Providers::default();
    registry.list.push(Provider {
        id: "cloud".into(),
        name: "Cloud".into(),
        capabilities: vec!["static".into(), "spa".into()],
        audiences: vec!["local".into(), "public".into()],
        default_audience: "public".into(),
        prompt: "Cloud".into(),
        handles: None,
    });
    let local = registry.get(LOCAL).unwrap().clone();
    let error = require_support(&registry, &local, &spa.needs, "local", None).unwrap_err();
    assert_eq!(
        error.message(),
        "Provider local can't publish this artifact: it doesn't support spa. Active providers that can: cloud."
    );
}

#[test]
fn artifact_wildcard_destination_is_a_provider_error() {
    let error = check_destination("wild", "wild:*".into()).unwrap_err();
    assert_eq!(
        error.message(),
        "Artifact provider wild failed: Destination wild:* must not contain * or ?"
    );
    assert_eq!(
        check_destination("wild", "wild:acct".into()).unwrap(),
        "wild:acct"
    );
}

#[test]
fn artifact_provider_from_json_reads_the_full_contract() {
    let value = json!({
        "id": "s3",
        "name": "S3",
        "capabilities": ["static"],
        "audiences": ["public"],
        "defaultAudience": "public",
        "prompt": "S3 prompt",
        "destination": {"$fn": "js:dest"},
        "create": {"$fn": "js:create"},
        "update": {"$fn": "js:update"},
        "delete": {"$fn": "js:delete"}
    });
    let provider = Provider::from_json(&value).unwrap();
    assert_eq!(provider.audiences, ["public"]);
    assert_eq!(provider.default_audience, "public");
    let handles = provider.handles.expect("plugin handles");
    assert_eq!(handles.destination.as_deref(), Some("js:dest"));
    assert_eq!(handles.read, None);
    let mut with_read = value.clone();
    with_read["read"] = json!({"$fn": "js:read"});
    let provider = Provider::from_json(&with_read).unwrap();
    assert_eq!(
        provider.handles.expect("handles").read.as_deref(),
        Some("js:read")
    );
    let native = Provider::local().native_json();
    let provider = Provider::from_json(&native).unwrap();
    assert_eq!(provider.id, LOCAL);
    assert_eq!(provider.audiences, ["local"]);
    assert_eq!(provider.default_audience, "local");
}

#[test]
fn artifact_plugin_publish_input_carries_bundle_and_receipt() {
    let bundle = read_bundle(
        &files(&[
            (
                "artifact.json",
                r#"{"assets":"public","server":"server.js"}"#,
            ),
            ("public/index.html", "<h1>x</h1>"),
            ("server.js", "export default {}"),
        ]),
        None,
        None,
    )
    .unwrap();
    let receipt = json!({"script": "app"});
    let call = PublishCall {
        id: "art_1",
        title: "App",
        visibility: "public",
        destination: "cloudflare:acct_1",
        session_id: Some("ses_1"),
        receipt: Some(&receipt),
    };
    let input = plugin_publish_input(&call, &bundle);
    assert_eq!(input["id"], "art_1");
    assert_eq!(input["visibility"], "public");
    assert_eq!(input["destination"], "cloudflare:acct_1");
    assert_eq!(input["manifest"]["assets"], "public");
    assert_eq!(input["manifest"]["server"], "server.js");
    assert_eq!(input["receipt"], receipt);
    assert_eq!(input["sessionID"], "ses_1");
    let asset = &input["assets"]["index.html"];
    assert_eq!(asset["contentType"], "text/html; charset=utf-8");
    assert_eq!(
        STANDARD.decode(asset["bytes"].as_str().unwrap()).unwrap(),
        b"<h1>x</h1>"
    );
    assert!(input["serverFiles"]["server.js"].is_string());
    assert!(input.get("files").is_none());
}

#[test]
fn artifact_get_inline_limits_match_upstream() {
    let files: Vec<(String, Vec<u8>)> = vec![
        ("index.html".into(), b"<h1>x</h1>".to_vec()),
        ("a.txt".into(), vec![b'a'; 64 * 1024]),
        ("b.txt".into(), vec![b'b'; 64 * 1024]),
        ("c.txt".into(), vec![b'c'; 64 * 1024]),
        ("d.txt".into(), vec![b'd'; 64 * 1024]),
        ("big.txt".into(), vec![b'x'; 65 * 1024]),
        ("logo.png".into(), vec![0x89, 0x50]),
    ];
    let (inlined, omitted) = inline_files(&files, "index.html");
    let keys: Vec<&str> = inlined.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(keys, ["index.html", "a.txt", "b.txt", "c.txt"]);
    let omitted_map: HashMap<&str, usize> = omitted.iter().map(|(p, n)| (p.as_str(), *n)).collect();
    assert_eq!(omitted_map.get("big.txt"), Some(&(65 * 1024)));
    assert_eq!(omitted_map.get("d.txt"), Some(&(64 * 1024)));
    assert_eq!(omitted_map.get("logo.png"), Some(&2));
}

#[test]
fn artifact_root_session_walks_to_the_root() {
    let parent = |id: &str| match id {
        "ses_child" => Some("ses_sub".to_string()),
        "ses_sub" => Some("ses_root".to_string()),
        _ => None,
    };
    assert_eq!(root_session_of("ses_child", parent), "ses_root");
    assert_eq!(root_session_of("ses_root", parent), "ses_root");
    let cycle = |id: &str| Some(if id == "ses_a" { "ses_b" } else { "ses_a" }.to_string());
    let root = root_session_of("ses_a", cycle);
    assert!(root == "ses_a" || root == "ses_b");
}

// ---- persistence -----------------------------------------------------------------------------

#[test]
fn artifact_persistence_roundtrips_all_columns() {
    let db = oc_storage::Database::memory().unwrap();
    let mut row = test_row("cloudflare");
    row.visibility = Some("public".into());
    row.destination = Some("cloudflare:acct_1".into());
    row.manifest = Manifest {
        assets: Some("dist".into()),
        spa: true,
        server: Some("server.js".into()),
        bindings: vec![Binding {
            name: "DB".into(),
            kind: "sqlite".into(),
            migrations: Some(vec!["migrations".into()]),
        }],
        crons: vec![Cron {
            schedule: "0 * * * *".into(),
            path: Some("/tasks".into()),
        }],
    };
    row.receipt =
        Some(json!({"script": "app", "bindings": {"DB": {"kind": "sqlite", "id": "d1"}}}));
    insert_row(&db, &row).unwrap();
    let loaded = load_row(&db, &row.id, &row.project_id).unwrap().unwrap();
    assert_eq!(loaded, row);
    assert!(load_row(&db, &row.id, "prj_other").unwrap().is_none());
    let listed = list_rows(&db, &row.project_id, None, None).unwrap();
    assert_eq!(listed, vec![row.clone()]);
    assert!(
        list_rows(&db, &row.project_id, None, Some("local"))
            .unwrap()
            .is_empty()
    );
    assert_eq!(locate(&db, &row.id).as_deref(), Some("/tmp/work"));
    let mut updated = row.clone();
    updated.title = "Renamed".into();
    updated.updated = 300;
    update_row(&db, &updated).unwrap();
    assert_eq!(
        load_row(&db, &row.id, &row.project_id)
            .unwrap()
            .unwrap()
            .title,
        "Renamed"
    );
    delete_row(&db, &row.id).unwrap();
    assert!(load_row(&db, &row.id, &row.project_id).unwrap().is_none());
}

#[test]
fn artifact_corrupt_manifest_is_a_defect() {
    let db = oc_storage::Database::memory().unwrap();
    let row = test_row("local");
    insert_row(&db, &row).unwrap();
    db.with(|c| {
        c.execute(
            "UPDATE artifact SET manifest = 'not json' WHERE id = ?1",
            params![row.id],
        )
    })
    .unwrap();
    let error = load_row(&db, &row.id, &row.project_id).unwrap_err();
    assert!(matches!(error, Error::Defect(_)), "{error:?}");
}

// ---- service cycles (local provider) ---------------------------------------------------------

#[tokio::test]
async fn artifact_service_local_cycle_create_get_update_delete() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    assert!(service.enabled());
    let created = service
        .create(CreateInput {
            title: "Report".into(),
            files: files(&[
                ("index.html", "<h1>v1</h1>"),
                ("assets/app.js", "console.log(1)"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(created.provider, LOCAL);
    assert_eq!(created.visibility.as_deref(), Some("local"));
    assert_eq!(created.url, view_url(&created.id));

    let content = service.get(&created.id).await.unwrap();
    assert_eq!(content["source"], "snapshot");
    assert_eq!(content["info"]["visibility"], "local");
    assert_eq!(content["files"]["index.html"], "<h1>v1</h1>");
    assert_eq!(content["files"]["assets/app.js"], "console.log(1)");
    assert_eq!(content["omitted"].as_object().unwrap().len(), 0);

    let updated = service
        .update(
            &created.id,
            UpdateInput {
                files: files(&[("index.html", "<h1>v2</h1>")]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.url, created.url);
    let content = service.get(&created.id).await.unwrap();
    assert_eq!(content["files"]["index.html"], "<h1>v2</h1>");
    assert!(content["files"].get("assets/app.js").is_none());

    let listed = service.list(None, None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        locate(&setup.app.db, &created.id).unwrap(),
        setup.location.key
    );

    service.remove(&created.id).await.unwrap();
    assert!(matches!(
        service.info(&created.id).unwrap_err(),
        Error::NotFound(_)
    ));
    assert!(
        !setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .exists()
    );
}

#[tokio::test]
async fn artifact_service_disabled_location_refuses() {
    let setup = setup(false).await;
    let service = Service::new(&setup.app, &setup.location);
    assert!(!service.enabled());
    assert!(matches!(
        service.list(None, None).unwrap_err(),
        Error::Disabled
    ));
}

#[tokio::test]
async fn artifact_service_update_carries_over_omitted_files() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let big = "x".repeat(65 * 1024);
    let created = service
        .create(CreateInput {
            title: "Large".into(),
            files: vec![
                ("index.html".into(), b"<h1>v1</h1>".to_vec()),
                ("data.json".into(), big.into_bytes()),
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    let read = service.get(&created.id).await.unwrap();
    assert_eq!(read["omitted"]["data.json"], 65 * 1024);
    service
        .update(
            &created.id,
            UpdateInput {
                files: files(&[("index.html", "<h1>v2</h1>")]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let on_disk = std::fs::read(
        setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("data.json"),
    )
    .unwrap();
    assert_eq!(on_disk.len(), 65 * 1024);
    service
        .update(
            &created.id,
            UpdateInput {
                files: files(&[("index.html", "<h1>v3</h1>")]),
                complete: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        !setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("data.json")
            .exists()
    );
}

#[tokio::test]
async fn artifact_service_manifest_assets_layout() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let refused = service
        .create(CreateInput {
            title: "App".into(),
            files: files(&[
                ("artifact.json", r#"{"assets":"dist","server":"server.js"}"#),
                ("dist/index.html", "<h1>App</h1>"),
                ("server.js", "export default {}"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::Invalid { .. }), "{refused:?}");
    let created = service
        .create(CreateInput {
            title: "App".into(),
            files: files(&[
                ("artifact.json", r#"{"assets":"dist"}"#),
                ("dist/index.html", "<h1>App</h1>"),
                ("dist/app.js", "console.log(1)"),
                ("src/secret.ts", "stays"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(created.entry, "index.html");
    let served = service.read_local_file(&created.id, None).unwrap();
    assert_eq!(served.bytes, b"<h1>App</h1>");
    let asset = service
        .read_local_file(&created.id, Some("app.js"))
        .unwrap();
    assert_eq!(asset.bytes, b"console.log(1)");
    assert!(
        !setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("src")
            .exists()
    );
    let content = service.get(&created.id).await.unwrap();
    assert_eq!(content["files"]["dist/index.html"], "<h1>App</h1>");
    assert!(content["files"].get("src/secret.ts").is_none());
}

#[tokio::test]
async fn artifact_service_remove_missing_provider_keeps_record() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let mut row = test_row("ghost");
    row.project_id = setup.location.project.id.clone();
    row.directory = setup.location.key.clone();
    insert_row(&setup.app.db, &row).unwrap();
    let error = service.remove(&row.id).await.unwrap_err();
    assert!(matches!(error, Error::ProviderNotFound(_)), "{error:?}");
    assert!(service.info(&row.id).is_ok());
    let error = service
        .update(
            &row.id,
            UpdateInput {
                files: files(&[("index.html", "x")]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ProviderNotFound(_)), "{error:?}");
}

#[tokio::test]
async fn artifact_service_destination_pinned_refuses_update() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let mut row = test_row("local");
    row.project_id = setup.location.project.id.clone();
    row.directory = setup.location.key.clone();
    row.destination = Some("elsewhere".into());
    insert_row(&setup.app.db, &row).unwrap();
    let error = service
        .update(
            &row.id,
            UpdateInput {
                files: files(&[("index.html", "x")]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Invalid { .. }), "{error:?}");
    assert!(
        error
            .message()
            .contains("was published to elsewhere, but provider local now publishes to local")
    );
    let error = service.remove(&row.id).await.unwrap_err();
    assert!(matches!(error, Error::Invalid { .. }), "{error:?}");
    assert!(service.info(&row.id).is_ok());
}

#[tokio::test]
async fn artifact_service_concurrent_updates_do_not_race() {
    let setup = setup(true).await;
    let app = setup.app.clone();
    let location = Arc::new(setup.location);
    let service = Service::new(&app, &location);
    let created = service
        .create(CreateInput {
            title: "Race".into(),
            files: files(&[("index.html", "<h1>v0</h1>")]),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for i in 0..16 {
        let app = app.clone();
        let location = location.clone();
        let id = created.id.clone();
        tasks.push(tokio::spawn(async move {
            let service = Service::new(&app, &location);
            service
                .update(
                    &id,
                    UpdateInput {
                        title: Some(format!("Revision {i}")),
                        files: vec![
                            ("index.html".into(), format!("<h1>v{i}</h1>").into_bytes()),
                            (format!("assets/{i}.txt"), vec![b'x'; 256 * 1024]),
                        ],
                        ..Default::default()
                    },
                )
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let service = Service::new(&app, &location);
    let content = service.get(&created.id).await.unwrap();
    assert!(
        content["files"]["index.html"]
            .as_str()
            .unwrap()
            .starts_with("<h1>v")
    );
}

#[tokio::test]
async fn artifact_service_providers_payload_shape() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let providers = service.providers().await.unwrap();
    assert_eq!(providers.len(), 1);
    let local = &providers[0];
    assert_eq!(local["id"], "local");
    assert_eq!(local["audiences"], json!(["local"]));
    assert_eq!(local["defaultAudience"], "local");
    assert_eq!(local["default"], true);
}
