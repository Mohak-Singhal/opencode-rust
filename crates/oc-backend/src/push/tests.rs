use super::*;
use base64::Engine as _;
use std::collections::VecDeque;

mod more;
mod more2;
#[derive(Default)]
struct MockRelay {
    results: std::sync::Mutex<VecDeque<Result<u16, String>>>,
    requests: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
}

#[async_trait::async_trait]
impl PushRelayTransport for MockRelay {
    async fn post(&self, url: &str, body: &serde_json::Value) -> Result<u16, String> {
        self.requests
            .lock()
            .unwrap()
            .push((url.to_string(), body.clone()));
        self.results.lock().unwrap().pop_front().unwrap_or(Ok(200))
    }
}

fn test_engine() -> (std::sync::Arc<Engine>, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| {
        let path = root.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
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
    let app = oc_core::app::App::new(global, oc_storage::Database::memory().unwrap(), "1.2.3");
    (Engine::new(app), root)
}

fn stored_test_device(id: &str) -> Stored {
    Stored {
        id: id.into(),
        name: "Mock phone".into(),
        platform: PushPlatform::Ios,
        callback_url: "https://notify.dev.opencode.ai/v2/notify/mock".into(),
        expires_at: now() + 60_000,
        phone_key: String::new(),
        server_key: String::new(),
        secret: base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        settings: PushDeviceSettings {
            default: PushLevel::All,
        },
        sessions: IndexMap::new(),
        paused: false,
        created_at: now(),
        updated_at: now(),
    }
}

fn insert_top_level_session(engine: &Engine, id: &str) {
    engine.app.db.with(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, time_active, sandboxes) VALUES ('global', '/push-test', 1, 1, 0, '[]')",
                [],
            )?;
            conn.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated) VALUES (?1, 'global', 'push-test', '/push-test', 'Push test', '2.4.2', 1, 1)",
                [id],
            )?;
            Ok(())
        }).unwrap();
}

async fn wait_until(mut ready: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(ready(), "timed out waiting for push watcher state");
}

struct ReRegisterRelay {
    engine: std::sync::Arc<Engine>,
    replacement: Stored,
}

#[async_trait::async_trait]
impl PushRelayTransport for ReRegisterRelay {
    async fn post(&self, _url: &str, _body: &serde_json::Value) -> Result<u16, String> {
        // Simulate a registration changing the callback while the old callback is in flight.
        save(&self.engine, &self.replacement).unwrap();
        Ok(410)
    }
}

fn open_relay_box(device: &Stored, req: &serde_json::Value) -> serde_json::Value {
    let boxed = req["box"]
        .as_str()
        .expect("relay request should contain box");
    let plain = oc_core::push::open(&device.secret, &device.id, boxed)
        .expect("relay box should decrypt with device secret and id");
    serde_json::from_str(&plain).expect("decrypted box should be valid json")
}
