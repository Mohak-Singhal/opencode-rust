use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_attempt_asks_for_the_code_and_shows_errors() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        oauth_mode: "code".into(),
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(false, Some("paste".into()), true);
    drive_until(&mut a, &mut rx, 2000, |a| {
        matches!(
            a.dialogs.last().map(|d| &d.body),
            Some(crate::ui::dialog::Body::Prompt(_))
        )
    })
    .await;
    let lines = render(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("Paste a code"))
        .unwrap();
    assert_eq!(inner(&lines[y + 2]), "Enter code: ABCD-12345");
    assert_eq!(inner(&lines[y + 4]), "https://example.test/paste");
    assert_eq!(inner(&lines[y + 6]), "Authorization code");
    for c in "bad".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 2000, |a| {
        texts(a).contains("Authentication failed")
    })
    .await;
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 6]), "Authentication failed");
    assert_eq!(inner(&lines[y + 8]), "bad");
    a.on_key(Stroke::ctrl("u"));
    for c in "good".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 2000, |a| a.dialogs.is_empty()).await;
    assert_eq!(
        state
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|r| r.path.ends_with("/complete"))
            .map(|r| r.body.clone())
            .collect::<Vec<_>>(),
        [json!({ "code": "bad" }), json!({ "code": "good" })]
    );
    assert!(!requests(&state).iter().any(|r| r.0 == "DELETE"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_command_shows_its_output_until_it_finishes() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        command: vec![
            json!({ "status": "pending" }),
            json!({ "status": "pending", "message": "Open the page to continue.\n" }),
            json!({ "status": "complete" }),
        ],
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(false, Some("cmd".into()), true);
    let lines = render(&mut a, 100, 30);
    let y = lines.iter().position(|l| l.contains("Log in")).unwrap();
    assert_eq!(col(&lines[y], "Log in"), 9);
    assert_eq!(col(&lines[y], "esc close") + "esc close".len(), 91);
    assert_eq!(lines[y + 6].trim(), "Starting command…");
    drive_until(&mut a, &mut rx, 3000, |a| {
        texts(a).contains("Open the page")
    })
    .await;
    let lines = render(&mut a, 100, 30);
    assert_eq!(lines[y + 3].trim(), "Open the page to continue.");
    assert_eq!(lines[y + 6].trim(), "Waiting for command to finish…");
    let t = a.theme().clone();
    let buf = frame(&mut a, 100, 30);
    assert_eq!(buf[(6, y as u16 + 2)].bg, t.background.raised.high.tui());
    drive_until(&mut a, &mut rx, 3000, |a| a.dialogs.is_empty()).await;
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Connected Cmd")
    );
}

// ---- 2.2.7 -----------------------------------------------------------------------------------
/// #61706, #62929: an auto attempt with `paste: true` is a prompt for the redirect URL; the status poll still
/// settles it. Enter on an empty prompt opens the link; a failed completion shows its error and keeps waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paste_attempt_takes_the_redirect_url() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        oauth_mode: "auto".into(),
        paste: true,
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(false, Some("device".into()), true);
    drive_until(&mut a, &mut rx, 2000, |a| {
        matches!(
            a.dialogs.last().map(|d| &d.body),
            Some(crate::ui::dialog::Body::Prompt(_))
        )
    })
    .await;
    assert_eq!(a.integration_top_step(), Some("auto"));
    let lines = render(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("Device login"))
        .unwrap();
    assert_eq!(inner(&lines[y + 2]), "Enter code: ABCD-12345");
    assert_eq!(inner(&lines[y + 4]), "https://example.test/device");
    assert_eq!(
        inner(&lines[y + 6]),
        "Waiting for authorization… Press enter to open the"
    );
    assert_eq!(
        inner(&lines[y + 7]),
        "link. If the browser can't reach this machine, paste"
    );
    assert_eq!(inner(&lines[y + 8]), "the URL it was redirected to.");
    assert_eq!(inner(&lines[y + 10]), "Redirect URL");
    assert_eq!(inner(&lines[y + 12]), "submit enter  copy link tab");
    // `o` and `c` type into the prompt; tab copies the link's code (or the link).
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("tab"));
    assert_eq!(
        crate::clipboard::TEST_CLIPBOARD
            .with(|c| c.borrow().clone())
            .as_deref(),
        Some("ABCD-12345")
    );
    // Enter on an empty prompt opens the link (no request).
    a.on_key(Stroke::key("return"));
    assert!(!requests(&state).iter().any(|r| r.1.ends_with("/complete")));
    for c in "bad".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 2000, |a| {
        texts(a).contains("Authentication failed")
    })
    .await;
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 10]), "Authentication failed");
    assert_eq!(inner(&lines[y + 12]), "bad");
    a.on_key(Stroke::ctrl("u"));
    for c in "http://127.0.0.1:1/callback?code=x".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    state.lock().unwrap().oauth = vec![json!({ "status": "complete" })];
    drive_until(&mut a, &mut rx, 4000, |a| {
        a.toast
            .as_ref()
            .is_some_and(|t| t.message == "Connected Device")
    })
    .await;
    let completes: Vec<Value> = state
        .lock()
        .unwrap()
        .log
        .iter()
        .filter(|r| r.path.ends_with("/complete"))
        .map(|r| r.body.clone())
        .collect();
    assert_eq!(
        completes,
        [
            json!({ "code": "bad" }),
            json!({ "code": "http://127.0.0.1:1/callback?code=x" })
        ]
    );
    assert!(a.dialogs.is_empty());
    assert!(!requests(&state).iter().any(|r| r.0 == "DELETE"));
}

/// #62245: after an MCP server's sign-in the `/mcp` list comes back with that server selected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_mcp_sign_in_returns_to_the_server_list() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        oauth_mode: "auto".into(),
        oauth: vec![json!({ "status": "complete" })],
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.store.location_mut("/work/proj").mcp = Some(vec![
        McpServer {
            name: "alpha".into(),
            status: McpStatus {
                status: "connected".into(),
                error: None,
            },
            integration_id: None,
        },
        McpServer {
            name: "device".into(),
            status: McpStatus {
                status: "needs_auth".into(),
                error: None,
            },
            integration_id: Some("device".into()),
        },
        McpServer {
            name: "zeta".into(),
            status: McpStatus {
                status: "connected".into(),
                error: None,
            },
            integration_id: None,
        },
    ]);
    a.run_command("mcp.list", None);
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("return"));
    assert_eq!(a.dialogs.len(), 1, "the sign-in takes the list's place");
    drive_until(&mut a, &mut rx, 4000, |a| {
        a.toast
            .as_ref()
            .is_some_and(|t| t.message == "Connected Device")
    })
    .await;
    let d = a.dialogs.last_mut().unwrap();
    assert_eq!(d.purpose, "mcp");
    assert_eq!(d.sel().unwrap().selected_value().as_deref(), Some("device"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripts_composer_cancel_posts_to_the_selected_job_cancel_route() {
    let state: Shared = Arc::new(Mutex::new(MockState::default()));
    let url = serve(state.clone()).await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = app();
    a.tx = tx;
    a.client = crate::api::Client::new(&url, None, "/work/proj");
    let sid = "ses_scripts";
    a.store.remember(SessionInfo {
        id: sid.into(),
        ..Default::default()
    });
    a.route = Route::Session(sid.into());
    a.store.jobs = vec![crate::api::types::JobInfo {
        id: "job_cancel_me".into(),
        kind: "codemode".into(),
        session_id: sid.into(),
        status: "running".into(),
        ..Default::default()
    }];
    a.composer = Some(crate::app::composer::Composer {
        tab: "scripts".into(),
        selected: 0,
    });

    assert!(a.composer_key(&Stroke::ctrl("d")));
    drive_until(&mut a, &mut rx, 2000, |_| {
        requests(&state).iter().any(|r| {
            r == &(
                "POST".into(),
                "/api/experimental/job/job_cancel_me/cancel".into(),
            )
        })
    })
    .await;
    assert!(requests(&state).contains(&(
        "POST".into(),
        "/api/experimental/job/job_cancel_me/cancel".into()
    )));
}
