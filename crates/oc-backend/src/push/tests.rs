use super::*;
use base64::Engine as _;
use std::collections::VecDeque;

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

#[test]
fn view_clear_boundary_matches_upstream() {
    assert!(!view_clears(9_999, 5_000));
    assert!(view_clears(10_000, 5_000));
    assert!(view_clears(10_001, 5_000));
    assert!(!view_clears(1_000, 5_000));
}

#[test]
fn notification_payloads_keep_the_relay_limit_and_mark_truncation() {
    let notification = Notification {
        id: "form-1".into(),
        kind: "form".into(),
        session_id: "ses_1".into(),
        directory: "/repo".into(),
        time: 1,
        title: "OpenCode".into(),
        body: "尋".repeat(800),
        data: json!({"resources":["resource-".repeat(500),"later"]}),
        attention: true,
    };
    let message = notification_message(&notification);
    assert!(message.len() <= 2600, "payload bytes: {}", message.len());
    let value: serde_json::Value = serde_json::from_str(&message).unwrap();
    assert_eq!(value["data"]["truncated"], true);
    assert_eq!(value["type"], "form");
    assert_eq!(value["time"], 1);
    assert_eq!(value["directory"], "/repo");
    assert_eq!(value["attention"], true);
    assert_eq!(value["data"]["resourceCount"], 2);
    let body = value["body"].as_str().unwrap();
    assert_eq!(body.chars().count(), 200);
    assert!(body.ends_with('…'));
    assert!(value["data"]["resources"][0].as_str().unwrap().len() < 4500);
}

#[test]
fn oversized_data_uses_upstream_cut_order_before_compacting() {
    let notification = Notification {
        id: "form-2".into(),
        kind: "form".into(),
        session_id: "ses_1".into(),
        directory: "/repo".into(),
        time: 2,
        title: "OpenCode".into(),
        body: "Question".into(),
        data: json!({"inlineReply":true,"text":"verbose".repeat(500),"error":{"type":"provider","message":"failure ".repeat(500)}}),
        attention: true,
    };
    let value: serde_json::Value =
        serde_json::from_str(&notification_message(&notification)).unwrap();
    assert!(value["data"].get("inlineReply").is_none());
    assert!(value["data"].get("text").is_none());
    assert_eq!(value["data"]["truncated"], true);
    assert!(
        value["data"]["error"]["message"]
            .as_str()
            .unwrap()
            .ends_with('…')
    );
}

#[test]
fn clear_payload_matches_the_upstream_v2_envelope() {
    assert_eq!(
        clear_message("form_1", 42),
        r#"{"v":1,"type":"clear","ids":["form_1"],"time":42}"#
    );
}

#[test]
fn sent_target_tracking_keeps_previous_recipients_and_deduplicates() {
    let previous = json!({"sessionID":"ses_1","devices":["device_b","device_a"]});
    let current = vec!["device_a".to_string(), "device_c".to_string()];
    assert_eq!(
        merge_sent_devices(Some(&previous), &current),
        ["device_a", "device_b", "device_c"]
    );
}

#[test]
fn question_payload_preserves_reply_target_fields_and_choice_details() {
    let form = json!({
        "id":"form_1","title":"Pick","metadata":{"kind":"question","tool":{"messageID":"msg_1","id":"call_1"}},
        "fields":[{"key":"answer","type":"string","title":"Answer","description":"Choose","custom":true,
            "options":[{"label":"One","value":"1","description":"First"},{"label":"Two"}]},
            {"key":"why","type":"text"}]
    });
    let value = question_data(&form, "ses_child");
    assert_eq!(value["replySessionID"], "ses_child");
    assert_eq!(value["fieldCount"], 2);
    assert!(value.get("inlineReply").is_none());
    assert_eq!(value["source"]["messageID"], "msg_1");
    assert_eq!(value["fields"][0]["options"][0]["value"], "1");
    assert_eq!(value["fields"][0]["options"][1].get("value"), None);
}

#[test]
fn permission_payload_advertises_available_decisions() {
    let request = json!({"action":"file.write","resources":["src/lib.rs"],"save":["allow"],"message":"why","source":{"type":"tool"}});
    let value = permission_data(&request, "ses_child", "perm_1");
    assert_eq!(value["replySessionID"], "ses_child");
    assert_eq!(value["decisions"], json!(["once", "always", "reject"]));
    assert_eq!(value["save"], json!(["allow"]));
    assert_eq!(value["message"], "why");
}

#[tokio::test]
async fn relay_posts_encrypted_v2_boxes_and_retries_server_failures() {
    let relay = MockRelay::default();
    *relay.results.lock().unwrap() = VecDeque::from([Ok(503), Ok(204)]);
    let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    assert_eq!(
        relay_send(
            "device_1",
            &secret,
            "https://relay.invalid/v2/notify/token",
            "{\"v\":1}",
            false,
            &relay
        )
        .await,
        RelayResult::Sent
    );
    let requests = relay.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|(url, _)| url == "https://relay.invalid/v2/notify/token")
    );
    assert_eq!(requests[0].1, requests[1].1);
    assert_eq!(requests[0].1.as_object().unwrap().len(), 1);
    let boxed = base64::engine::general_purpose::STANDARD
        .decode(requests[0].1["box"].as_str().unwrap())
        .unwrap();
    assert!(boxed.len() > 12 + 16);
}

#[tokio::test]
async fn relay_stops_for_gone_devices_and_client_rejections() {
    for (status, expected) in [
        (404, RelayResult::Gone),
        (410, RelayResult::Gone),
        (400, RelayResult::Rejected),
        (403, RelayResult::Rejected),
    ] {
        let relay = MockRelay::default();
        *relay.results.lock().unwrap() = VecDeque::from([Ok(status), Ok(200)]);
        let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let result = relay_send(
            "device_1",
            &secret,
            "https://relay.invalid/v2/notify/token",
            "{}",
            true,
            &relay,
        )
        .await;
        assert_eq!(result, expected);
        let requests = relay.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1["silent"], true);
        assert_eq!(requests[0].1.as_object().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn gone_relay_responses_remove_the_durable_device_record() {
    for status in [404, 410] {
        let (engine, _root) = test_engine();
        let device = stored_test_device(&format!("device_{status}"));
        save(&engine, &device).unwrap();
        let relay = MockRelay::default();
        *relay.results.lock().unwrap() = VecDeque::from([Ok(status)]);

        push_one_with_relay(&engine, &device, "{}", false, &relay).await;

        assert!(
            stored(&engine, &device.id).unwrap().is_none(),
            "status {status}"
        );
        assert_eq!(relay.requests.lock().unwrap().len(), 1);
    }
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

#[tokio::test]
async fn gone_response_for_old_callback_preserves_reregistered_device() {
    let (engine, _root) = test_engine();
    let original = stored_test_device("device_reregistered");
    save(&engine, &original).unwrap();
    let mut replacement = original.clone();
    replacement.callback_url = "https://notify.dev.opencode.ai/v2/notify/new-token".into();
    replacement.updated_at += 1;
    let relay = ReRegisterRelay {
        engine: engine.clone(),
        replacement: replacement.clone(),
    };

    push_one_with_relay(&engine, &original, "{}", false, &relay).await;

    assert_eq!(
        stored(&engine, &original.id).unwrap().unwrap().callback_url,
        replacement.callback_url
    );
}

#[tokio::test]
async fn bus_archive_and_delete_events_clear_sent_targets_and_bells() {
    let (engine, _root) = test_engine();
    let mut device = stored_test_device("device_bus");
    device.sessions.insert(
        "ses_deleted".into(),
        PushBell {
            level: PushLevel::Attention,
            until: None,
        },
    );
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));
    engine
        .app
        .db
        .kv_set(
            "push:sent:notify_archived",
            &json!({"sessionID":"ses_archived","devices":[device.id.clone()]}),
        )
        .unwrap();
    engine
        .app
        .db
        .kv_set(
            "push:sent:notify_deleted",
            &json!({"sessionID":"ses_deleted","devices":[device.id.clone()]}),
        )
        .unwrap();

    engine.app.bus.publish(
        "session.archived",
        json!({"sessionID":"ses_archived"}),
        None,
    );
    for _ in 0..100 {
        if engine
            .app
            .db
            .kv_get("push:sent:notify_archived")
            .unwrap()
            .is_none()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        engine
            .app
            .db
            .kv_get("push:sent:notify_archived")
            .unwrap()
            .is_none()
    );
    wait_until(|| !relay.requests.lock().unwrap().is_empty()).await;
    assert_eq!(relay.requests.lock().unwrap()[0].1["silent"], true);

    engine
        .app
        .bus
        .publish("session.deleted", json!({"sessionID":"ses_deleted"}), None);
    for _ in 0..100 {
        let current = stored(&engine, &device.id).unwrap().unwrap();
        if !current.sessions.contains_key("ses_deleted") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let current = stored(&engine, &device.id).unwrap().unwrap();
    assert!(!current.sessions.contains_key("ses_deleted"));
    assert!(
        engine
            .app
            .db
            .kv_get("push:sent:notify_deleted")
            .unwrap()
            .is_none()
    );
    wait_until(|| relay.requests.lock().unwrap().len() >= 2).await;
    assert!(
        relay
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.1["silent"] == true)
    );
    set_test_relay(&engine, None);
}

#[tokio::test]
async fn bus_question_delivery_and_reply_clear_use_registered_device() {
    let (engine, _root) = test_engine();
    insert_top_level_session(&engine, "ses_bus_question");
    let device = stored_test_device("device_bus_question");
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));
    engine.app.bus.publish(
            "form.created",
            json!({"form":{"id":"form_bus_question","sessionID":"ses_bus_question","title":"Question","metadata":{"kind":"question"},"fields":[{"key":"answer","type":"string","title":"Choose","options":[{"label":"Yes"}]}]}}),
            None,
        );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:form_bus_question")
            .unwrap()
            .is_some()
            && !relay.requests.lock().unwrap().is_empty()
    })
    .await;
    let sent = engine
        .app
        .db
        .kv_get("push:sent:form_bus_question")
        .unwrap()
        .unwrap();
    assert_eq!(sent["sessionID"], "ses_bus_question");
    assert_eq!(sent["devices"], json!([device.id]));
    let first = relay.requests.lock().unwrap()[0].1.clone();
    assert!(
        first
            .get("box")
            .and_then(serde_json::Value::as_str)
            .is_some()
    );
    assert!(first.get("silent").is_none());
    engine.app.bus.publish(
        "form.replied",
        json!({"id":"form_bus_question","sessionID":"ses_bus_question"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:form_bus_question")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() >= 2
    })
    .await;
    assert_eq!(relay.requests.lock().unwrap()[1].1["silent"], true);
    set_test_relay(&engine, None);
}

#[tokio::test]
async fn watcher_lifecycle_requires_a_step_and_respects_view_delay() {
    let (engine, _root) = test_engine();
    insert_top_level_session(&engine, "ses_bus_lifecycle");
    let device = stored_test_device("device_bus_lifecycle");
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));
    engine.app.bus.publish(
        "session.execution.succeeded",
        json!({"sessionID":"ses_bus_lifecycle"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(
        engine
            .app
            .db
            .kv_get("push:sent:ses_bus_lifecycle")
            .unwrap()
            .is_none()
    );
    engine.app.bus.publish(
        "session.step.started",
        json!({"sessionID":"ses_bus_lifecycle"}),
        None,
    );
    engine.app.bus.publish(
        "session.execution.succeeded",
        json!({"sessionID":"ses_bus_lifecycle"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:ses_bus_lifecycle")
            .unwrap()
            .is_some()
            && !relay.requests.lock().unwrap().is_empty()
    })
    .await;
    let recent_idle = oc_schema::id::now_ms();
    engine.app.bus.publish(
        "session.viewed",
        json!({"sessionID":"ses_bus_lifecycle","idle":recent_idle}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(
        engine
            .app
            .db
            .kv_get("push:sent:ses_bus_lifecycle")
            .unwrap()
            .is_some()
    );
    engine.app.bus.publish(
        "session.viewed",
        json!({"sessionID":"ses_bus_lifecycle","idle":recent_idle.saturating_sub(6_000)}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:ses_bus_lifecycle")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() >= 2
    })
    .await;
    assert_eq!(
        relay.requests.lock().unwrap().last().unwrap().1["silent"],
        true
    );
    set_test_relay(&engine, None);
}

#[tokio::test]
async fn relay_gives_up_after_three_network_or_server_failures() {
    let relay = MockRelay::default();
    *relay.results.lock().unwrap() = VecDeque::from([Err("offline".into()), Ok(503), Ok(502)]);
    let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    assert_eq!(
        relay_send(
            "device_1",
            &secret,
            "https://relay.invalid/v2/notify/token",
            "{}",
            false,
            &relay
        )
        .await,
        RelayResult::Failed
    );
    assert_eq!(relay.requests.lock().unwrap().len(), 3);
}

fn open_relay_box(device: &Stored, req: &serde_json::Value) -> serde_json::Value {
    let boxed = req["box"]
        .as_str()
        .expect("relay request should contain box");
    let plain = oc_core::push::open(&device.secret, &device.id, boxed)
        .expect("relay box should decrypt with device secret and id");
    serde_json::from_str(&plain).expect("decrypted box should be valid json")
}

#[tokio::test]
async fn bus_permission_asked_reply_and_interrupted_clear_and_hold_turn() {
    let (engine, _root) = test_engine();
    insert_top_level_session(&engine, "ses_perm_test");
    let device = stored_test_device("device_perm_test");
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));

    engine.app.bus.publish(
        "permission.asked",
        json!({
            "id": "req_perm_1",
            "sessionID": "ses_perm_test",
            "action": "bash",
            "permission": "bash",
            "patterns": ["ls"]
        }),
        None,
    );
    wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
    let first = open_relay_box(&device, &relay.requests.lock().unwrap()[0].1);
    assert_eq!(first["type"], "permission");
    assert_eq!(first["data"]["requestID"], "req_perm_1");
    assert_eq!(first["data"]["action"], "bash");

    engine.app.bus.publish(
        "permission.replied",
        json!({"sessionID": "ses_perm_test", "requestID": "req_perm_1", "reply": "once"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:req_perm_1")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() == 2
    })
    .await;
    let cleared = open_relay_box(&device, &relay.requests.lock().unwrap()[1].1);
    assert_eq!(cleared["type"], "clear");
    assert_eq!(cleared["ids"], json!(["req_perm_1"]));

    engine.app.bus.publish(
        "permission.asked",
        json!({
            "id": "req_perm_2",
            "sessionID": "ses_perm_test",
            "action": "edit",
            "permission": "edit"
        }),
        None,
    );
    wait_until(|| relay.requests.lock().unwrap().len() == 3).await;
    engine.app.bus.publish(
        "session.step.started",
        json!({"sessionID": "ses_perm_test"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    engine.app.bus.publish(
        "session.execution.interrupted",
        json!({"sessionID": "ses_perm_test"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:req_perm_2")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() == 4
    })
    .await;
    let interrupted_clear = open_relay_box(&device, &relay.requests.lock().unwrap()[3].1);
    assert_eq!(interrupted_clear["type"], "clear");
    assert_eq!(interrupted_clear["ids"], json!(["req_perm_2"]));
    // Interrupted runs never deliver a turn notification afterwards.
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert_eq!(relay.requests.lock().unwrap().len(), 4);
    set_test_relay(&engine, None);
}

#[tokio::test]
async fn bus_form_cancelled_and_user_inbox_clear() {
    let (engine, _root) = test_engine();
    insert_top_level_session(&engine, "ses_inbox_test");
    let device = stored_test_device("device_inbox_test");
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));

    engine.app.bus.publish(
            "form.created",
            json!({"form":{"id":"form_cancel_1","sessionID":"ses_inbox_test","title":"Confirm","metadata":{"kind":"question"},"fields":[{"key":"ok","type":"string","title":"Proceed?"}]}}),
            None,
        );
    wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
    engine.app.bus.publish(
        "form.cancelled",
        json!({"id": "form_cancel_1", "sessionID": "ses_inbox_test"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:form_cancel_1")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() == 2
    })
    .await;
    let cancelled = open_relay_box(&device, &relay.requests.lock().unwrap()[1].1);
    assert_eq!(cancelled["type"], "clear");
    assert_eq!(cancelled["ids"], json!(["form_cancel_1"]));

    engine.app.bus.publish(
        "session.step.started",
        json!({"sessionID": "ses_inbox_test"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    engine.app.bus.publish(
        "session.execution.succeeded",
        json!({"sessionID": "ses_inbox_test"}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:ses_inbox_test")
            .unwrap()
            .is_some()
            && relay.requests.lock().unwrap().len() == 3
    })
    .await;
    let turn = open_relay_box(&device, &relay.requests.lock().unwrap()[2].1);
    assert_eq!(turn["type"], "turn");

    // Synthetic inbox items do not clear turn notifications.
    engine.app.bus.publish(
        "session.inbox.enqueued",
        json!({"sessionID": "ses_inbox_test", "item": {"type": "synthetic"}}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert_eq!(relay.requests.lock().unwrap().len(), 3);

    // User inbox items clear the session's turn notification.
    engine.app.bus.publish(
        "session.inbox.enqueued",
        json!({"sessionID": "ses_inbox_test", "item": {"type": "user"}}),
        None,
    );
    wait_until(|| {
        engine
            .app
            .db
            .kv_get("push:sent:ses_inbox_test")
            .unwrap()
            .is_none()
            && relay.requests.lock().unwrap().len() == 4
    })
    .await;
    let user_clear = open_relay_box(&device, &relay.requests.lock().unwrap()[3].1);
    assert_eq!(user_clear["type"], "clear");
    assert_eq!(user_clear["ids"], json!(["ses_inbox_test"]));
    set_test_relay(&engine, None);
}

#[tokio::test]
async fn bus_failed_turn_decodes_idle_message_id_text_error_background_and_subagent_hold() {
    let (engine, _root) = test_engine();
    insert_top_level_session(&engine, "ses_fail_test");
    let device = stored_test_device("device_fail_test");
    save(&engine, &device).unwrap();
    let relay = std::sync::Arc::new(MockRelay::default());
    set_test_relay(&engine, Some(relay.clone()));

    let long_text = format!("prefix-{}", "x".repeat(600));
    let expected_tail: String = long_text
        .chars()
        .rev()
        .take(500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let msg_data = json!({
        "agent": "build",
        "model": {"providerID": "anthropic", "id": "claude"},
        "content": [{"type": "text", "text": long_text}],
        "time": {"created": 100, "completed": 200}
    });
    engine
            .app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('msg_last_asst', 'ses_fail_test', 'assistant', 1, 100, 200, ?)",
                    rusqlite::params![msg_data.to_string()],
                )
            })
            .unwrap();

    let sub_release = std::sync::Arc::new(tokio::sync::Notify::new());
    let sub_wait = sub_release.clone();
    engine.app.jobs.start_input(oc_core::job::StartInput {
        id: "job_sub".into(),
        kind: "subagent".into(),
        title: Some("Sub".into()),
        metadata_session: None,
        recovery: Some(oc_tools::host::JobRecovery::Subagent {
            parent_session_id: "ses_fail_test".into(),
            child_session_id: "ses_child_sub".into(),
            agent: "explore".into(),
            description: "Sub".into(),
            outstanding: None,
        }),
        notification_id: None,
        background: true,
        run: Box::pin(async move {
            sub_wait.notified().await;
            Ok("done".into())
        }),
    });
    let code_release = std::sync::Arc::new(tokio::sync::Notify::new());
    let code_wait = code_release.clone();
    engine.app.jobs.start_input(oc_core::job::StartInput {
        id: "job_tool".into(),
        kind: "codemode".into(),
        title: Some("Code".into()),
        metadata_session: None,
        recovery: Some(oc_tools::host::JobRecovery::Codemode {
            session_id: "ses_fail_test".into(),
            job_id: "job_tool".into(),
        }),
        notification_id: None,
        background: true,
        run: Box::pin(async move {
            code_wait.notified().await;
            Ok("done".into())
        }),
    });

    // While a subagent job is running on the session, succeeded turn notification is held back.
    engine.app.bus.publish(
        "session.step.started",
        json!({"sessionID": "ses_fail_test"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    engine.app.bus.publish(
        "session.execution.succeeded",
        json!({"sessionID": "ses_fail_test"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(relay.requests.lock().unwrap().len(), 0);

    // Cancel the subagent job (leaving the codemode background job) and fire execution.failed.
    engine.app.jobs.cancel("job_sub");
    sub_release.notify_one();
    engine.app.bus.publish(
        "session.step.started",
        json!({"sessionID": "ses_fail_test"}),
        None,
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    engine.app.bus.publish(
        "session.execution.failed",
        json!({
            "sessionID": "ses_fail_test",
            "error": {
                "type": "api",
                "message": "boom",
                "status": 502,
                "retryAfterMs": 2500
            }
        }),
        None,
    );
    wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
    let payload = open_relay_box(&device, &relay.requests.lock().unwrap()[0].1);
    assert_eq!(payload["type"], "turn");
    assert_eq!(payload["data"]["outcome"], "failed");
    let idle_id = payload["data"]["idleMessageID"].as_str().unwrap();
    assert!(
        idle_id.starts_with("msg_"),
        "expected idleMessageID with msg_ prefix, got {idle_id}"
    );
    assert_eq!(payload["data"]["messageID"], "msg_last_asst");
    assert_eq!(payload["data"]["text"], expected_tail);
    assert_eq!(
        payload["data"]["error"],
        json!({"type": "api", "message": "boom", "status": 502, "retryAfterMs": 2500})
    );
    assert_eq!(payload["data"]["background"], json!({"codemode": 1}));
    code_release.notify_one();
    set_test_relay(&engine, None);
}
