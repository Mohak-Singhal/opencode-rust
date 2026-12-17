use super::*;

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
