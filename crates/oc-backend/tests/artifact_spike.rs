//! LIVE SPIKE (leaf-1.4.2 addendum): a fake promise-style artifact provider, mirroring
//! upstream's `packages/server/test/artifact.test.ts` fake-S3 plugin, registered through the
//! port's plugin sidecar (the rebuilt `host.js` bundle running under bun).
//!
//! Asserts the full round-trip through the real HTTP surface: provider listing, destination
//! resolution, create (with a receipt issued by the plugin), read-back, update receiving the
//! *created* receipt and returning a new one, and delete receiving the *updated* receipt.
//!
//! BLOCKED (2026-12-09 spike): every promise-style plugin fails to activate in the sidecar.
//! Upstream's promise adapter (`packages/plugin/src/promise/adapter.ts`, bundled into
//! `host.js`) eagerly reads `host.session.form.list` when building a plugin's context, but
//! the port's host context has no `session.form` group
//! (`crates/oc-plugin/host/src/context.ts:254-280`) and the Rust `BackendApi`
//! (`crates/oc-backend/src/plugins.rs`) handles no `session.form.*` tags. Activation dies with
//! `TypeError: undefined is not an object (evaluating 't.session.form.list')`, the plugin is
//! disabled, and no artifact transform ever registers. Fix belongs to the plugin-host owner:
//! add `form: {list, create, get, reply, cancel}` api tags to the session context, wire them
//! in BackendApi to the core form service, rebuild the bundle, then remove this `#[ignore]`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{Request, StatusCode};
use tower::ServiceExt as _;

const PLUGIN_JS: &str = r#"
const store = new Map()
const decoder = new TextDecoder()
const encoder = new TextEncoder()
import { appendFileSync } from "node:fs"
const LOG = __LOG_PATH__
const log = (line) => appendFileSync(LOG, line + "\n")
const decodeAssets = (assets) =>
  Object.fromEntries(Object.entries(assets).map(([k, v]) => [k, decoder.decode(v.bytes)]))
export default {
  id: "test-s3-artifacts",
  async setup(ctx) {
    await ctx.experimental.artifact.transform((editor) => {
      editor.add({
        id: "s3",
        name: "S3 Static",
        capabilities: ["static"],
        audiences: ["public"],
        defaultAudience: "public",
        prompt: "Artifacts go to a static S3 bucket.",
        async destination() {
          log("destination")
          return "s3:bucket"
        },
        async create(input) {
          store.set(input.id, decodeAssets(input.assets))
          log("create receipt-in=" + JSON.stringify(input.receipt ?? null))
          return { url: "https://artifacts.example.test/" + input.id + "/", receipt: { etag: "v1-" + input.id } }
        },
        async read(id) {
          const item = store.get(id) ?? {}
          return Object.fromEntries(Object.entries(item).map(([k, v]) => [k, encoder.encode(v)]))
        },
        async update(id, input) {
          store.set(id, decodeAssets(input.assets))
          log("update receipt-in=" + JSON.stringify(input.receipt ?? null))
          return { url: "https://artifacts.example.test/" + id + "/", receipt: { etag: "v2-" + id } }
        },
        async delete(id, receipt) {
          log("delete receipt-in=" + JSON.stringify(receipt ?? null))
          store.delete(id)
        },
      })
    })
  },
}
"#;

fn fixture() -> (tempfile::TempDir, Arc<oc_core::app::App>, String, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| {
        let p = root.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let enabled = path("enabled");
    let plugin_dir = path("custom-artifact-plugin");
    let log_path = plugin_dir.join("provider.log");
    let plugin_js = PLUGIN_JS.replace("__LOG_PATH__", &format!("{log_path:?}"));
    std::fs::write(
        plugin_dir.join("package.json"),
        r#"{"name":"custom-artifact-plugin","type":"module","exports":"./index.js"}"#,
    )
    .unwrap();
    std::fs::write(plugin_dir.join("index.js"), plugin_js).unwrap();
    std::fs::write(
        enabled.join("opencode.json"),
        format!(
            r#"{{"plugins":[{{"package":{}}}] ,"experimental":{{"artifacts":true}}}}"#,
            format!("{plugin_dir:?}")
        ),
    )
    .unwrap();
    let global = oc_util::Global {
        home: path("home"),
        data: path("data"),
        cache: path("cache"),
        config: path("config"),
        state: path("state"),
        tmp: path("tmp"),
        bin: path("bin"),
        log: path("log"),
        repos: path("repos"),
    };
    let db_path = global.data.join("opencode.db");
    let db = oc_storage::Database::open(&db_path, &global.data).unwrap();
    let app = oc_core::app::App::new(global, db, "test");
    (root, app, enabled.display().to_string(), log_path)
}

async fn call(
    router: &Router,
    method: &str,
    uri: String,
    body: Option<serde_json::Value>,
    dir_uri: &str,
) -> (StatusCode, serde_json::Value) {
    let full_uri = if uri.contains('?') {
        format!("{uri}&location%5Bdirectory%5D={dir_uri}")
    } else {
        format!("{uri}?location%5Bdirectory%5D={dir_uri}")
    };
    let body = body.map(|v| axum::body::Body::from(v.to_string()));
    let request = Request::builder()
        .method(method)
        .uri(full_uri)
        .header("content-type", "application/json")
        .body(body.unwrap_or(axum::body::Body::empty()))
        .unwrap();
    let res = router.clone().oneshot(request).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// The response object whether the envelope is bare or `{data: …}`.
fn data_of(v: &serde_json::Value) -> &serde_json::Value {
    v.get("data").unwrap_or(v)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "blocked on missing session.form in plugin host context (see file header); un-ignore after the host fix + bundle rebuild"]
async fn fake_s3_provider_round_trips_through_the_sidecar_with_receipt_threading() {
    let (_root, app, dir, log_path) = fixture();
    let opts = oc_server::ServerOptions {
        ready: true,
        ..Default::default()
    };
    let (router, _handle) = oc_backend::router(app, None, &opts).unwrap();

    // Poll the providers list until the sidecar has loaded the plugin and registered `s3`.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut providers = serde_json::Value::Null;
    loop {
        let (status, body) = call(
            &router,
            "GET",
            "/api/experimental/artifacts/providers".to_string(),
            None,
            &dir,
        )
        .await;
        providers = body;
        let ids: Vec<&str> = data_of(&providers)
            .as_array()
            .map(|list| list.iter().filter_map(|p| p["id"].as_str()).collect())
            .unwrap_or_default();
        if status == StatusCode::OK && ids.contains(&"s3") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "s3 provider never registered (status {status}): {providers}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let list = data_of(&providers).as_array().unwrap();
    assert!(
        list.iter().any(|p| p["id"] == "local"),
        "built-in local provider stays first: {providers}"
    );

    // Create through the s3 provider.
    let (status, created) = call(
        &router,
        "POST",
        "/api/experimental/artifacts".to_string(),
        Some(serde_json::json!({
            "provider": "s3",
            "title": "Shared bundle",
            "files": { "index.html": "<p>remote</p>" },
        })),
        &dir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let created = data_of(&created).clone();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["provider"], "s3");
    assert_eq!(
        created["url"],
        format!("https://artifacts.example.test/{id}/")
    );

    // Read back through the provider: files round-trip exactly.
    let (status, fetched) = call(
        &router,
        "GET",
        format!("/api/experimental/artifacts/{id}"),
        None,
        &dir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get failed: {fetched}");
    let fetched = data_of(&fetched);
    assert_eq!(fetched["files"]["index.html"], "<p>remote</p>");
    assert_eq!(
        fetched["receipt"]["etag"],
        format!("v1-{id}"),
        "the create receipt is persisted on the row: {fetched}"
    );

    // Update: the plugin must receive the create-time receipt, and issues a new one.
    let (status, updated) = call(
        &router,
        "PATCH",
        format!("/api/experimental/artifacts/{id}"),
        Some(serde_json::json!({ "files": { "index.html": "<p>v2</p>" } })),
        &dir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update failed: {updated}");
    let updated = data_of(&updated);
    assert_eq!(updated["url"], format!("https://artifacts.example.test/{id}/"));
    assert_eq!(updated["receipt"]["etag"], format!("v2-{id}"));

    // Delete: the plugin must receive the updated receipt; afterwards the row is gone.
    let (status, _) = call(
        &router,
        "DELETE",
        format!("/api/experimental/artifacts/{id}"),
        None,
        &dir,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        &router,
        "GET",
        format!("/api/experimental/artifacts/{id}"),
        None,
        &dir,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The plugin-side log proves destination resolution and both receipt hand-offs.
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(log.contains("destination"), "plugin log:\n{log}");
    assert!(log.contains("create receipt-in=null"), "plugin log:\n{log}");
    assert!(
        log.contains(&format!(r#"update receipt-in={{"etag":"v1-{id}"}}"#)),
        "update must receive the create receipt; plugin log:\n{log}"
    );
    assert!(
        log.contains(&format!(r#"delete receipt-in={{"etag":"v2-{id}"}}"#)),
        "delete must receive the update receipt; plugin log:\n{log}"
    );
}
