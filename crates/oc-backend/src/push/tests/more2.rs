use super::*;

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
