//! Additional shell-daemon tests (extracted from `shell/daemon_tests.rs`).

use super::*;

#[tokio::test]
async fn stops_a_timed_out_command_with_sigterm_then_sigkill_after_the_grace_period_and_keeps_it() {
    let env = env().await;
    env.fake.state.lock().trap.insert(1);
    let service = env.server();
    let info = create(&service, &env, "trap '' TERM; sleep 60", 10).await;
    until(|| !env.fake.signals(1).is_empty()).await;
    assert_eq!(env.fake.signals(1), vec!["SIGTERM"]);
    assert_eq!(service.get(&info.id).unwrap().status, ShellStatus::Running);
    assert_eq!(
        service.wait(&info.id).await.unwrap().status,
        ShellStatus::Timeout
    );
    assert_eq!(env.fake.signals(1), vec!["SIGTERM", "SIGKILL"]);
    let metadata = env.metadata(1);
    assert_eq!(metadata["stopReason"], "timeout");
    assert!(metadata.get("timeoutDeadline").is_none());
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(result.info.status, ShellStatus::Timeout);
    assert_eq!(result.info.signal.as_deref(), Some("SIGKILL"));
    assert_eq!(result.capture.unwrap().output, "");
    assert!(env.fake.ops("terminate").is_empty());
    assert!(Path::new(&info.file).exists());
}

#[tokio::test]
async fn forgets_a_command_in_the_daemon_before_deleting_its_file_on_remove_and_on_eviction() {
    let env = env().await;
    let service = env.server();
    let running = create(&service, &env, "sleep 60", 0).await;
    service.remove(&running.id).unwrap();
    until(|| !Path::new(&running.file).exists()).await;
    assert_eq!(
        env.fake
            .ops("terminate")
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>(),
        vec![json!(1)]
    );
    assert!(env.fake.process(1).is_none());
    let result = service.result(&running, 2000, 51200).await;
    assert_eq!(
        (result.info.status, result.capture.is_none()),
        (ShellStatus::Killed, true)
    );
    // Every shell reports exactly one exit: removing a running one ends it as killed, then deletes it.
    {
        let events = env.events.lock();
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                ShellEvent::Created { .. } => "created",
                ShellEvent::Exited {
                    status: ShellStatus::Killed,
                    ..
                } => "killed",
                ShellEvent::Exited { .. } => "exited",
                ShellEvent::Deleted { .. } => "deleted",
            })
            .collect();
        assert_eq!(kinds, vec!["created", "killed", "deleted"]);
    }

    let mut finished = Vec::new();
    for index in 0..26u64 {
        let info = create(&service, &env, &format!("echo {index}"), 0).await;
        env.fake.exit(index + 2, Some(0), None);
        service.wait(&info.id).await.unwrap();
        finished.push(info);
    }
    // Waiters resolve before retention runs, which forgets the process and then deletes its file.
    until(|| !Path::new(&finished[0].file).exists()).await;
    assert!(service.get(&finished[0].id).is_err());
    assert!(env.fake.process(2).is_none());
    assert!(Path::new(&finished[1].file).exists());
}

#[tokio::test]
async fn takes_its_commands_back_after_a_restart_and_leaves_other_locations_alone() {
    let env = env().await;
    env.fake.state.lock().trap.insert(4);
    let (running, exited, expiring, stopping, waited) = {
        let service = env.server();
        let tagged: Metadata = json!({"tag": "a"}).as_object().cloned().unwrap();
        let running = service
            .create(
                &invocation("running", 0),
                tagged,
                &env.placement(&env.directory),
            )
            .await
            .unwrap();
        let finished = create(&service, &env, "finished", 0).await;
        env.fake.output(2, "done\n");
        env.fake.exit(2, Some(3), None);
        let exited = within("wait finished", service.wait(&finished.id))
            .await
            .unwrap();
        let expiring = create(&service, &env, "expiring", 60_000).await;
        let stopping = create(&service, &env, "stopping", 0).await;
        service.stop(&stopping.id, ShellStatus::Killed).unwrap();
        until(|| !env.fake.signals(4).is_empty()).await;
        // A call waits on this one: a restart moves it to the background, so its timeout is not kept.
        let mut placement = env.placement(&env.directory);
        placement.waited = true;
        placement.tool_call = Some(ToolCall {
            session_id: "ses_1".into(),
            assistant_message_id: "msg_1".into(),
            call_id: "call_1".into(),
        });
        let waited = service
            .create(&invocation("waited", 60_000), Metadata::new(), &placement)
            .await
            .unwrap();
        until(|| env.metadata(4)["stopReason"] == "killed").await;
        (running, exited, expiring, stopping, waited)
    };
    // The previous server only detached from its commands.
    assert!(env.fake.ops("terminate").is_empty());
    assert!(env.fake.signals(1).is_empty());
    assert_eq!(env.fake.signals(4), vec!["SIGTERM"]);
    // The expiring command's deadline passes while no server runs.
    {
        let mut state = env.fake.state.lock();
        let process = state.processes.iter_mut().find(|p| p.id() == 3).unwrap();
        process.info["pipe"]["metadata"]["timeoutDeadline"] = json!(crate::util::now_ms() - 1);
    }

    let other = tempfile::tempdir().unwrap();
    let service = env.server();
    let elsewhere = other.path().to_string_lossy().into_owned();
    within(
        "recover elsewhere",
        service.recover(&elsewhere, None, "proj"),
    )
    .await;
    assert!(service.get(&running.id).is_err());
    assert!(service.list().is_empty());

    within("recover", service.recover(&env.directory, None, "proj")).await;
    let taken = service.get(&running.id).unwrap();
    assert_eq!(
        (taken.status, taken.command.as_str(), taken.pid),
        (ShellStatus::Running, "running", running.pid)
    );
    assert_eq!(
        (taken.file.as_str(), taken.metadata.get("tag")),
        (running.file.as_str(), Some(&json!("a")))
    );
    assert_eq!(service.get(&exited.id).unwrap(), exited);
    assert_eq!(
        service
            .result(&exited, 2000, 51200)
            .await
            .capture
            .unwrap()
            .output,
        "done\n"
    );
    // The deadline passed during the restart, and the interrupted stop goes straight to SIGKILL.
    assert_eq!(
        within("wait expiring", service.wait(&expiring.id))
            .await
            .unwrap()
            .status,
        ShellStatus::Timeout
    );
    assert_eq!(env.fake.signals(3), vec!["SIGTERM"]);
    assert_eq!(
        within("wait stopping", service.wait(&stopping.id))
            .await
            .unwrap()
            .status,
        ShellStatus::Killed
    );
    assert_eq!(env.fake.signals(4), vec!["SIGTERM", "SIGKILL"]);
    assert!(env.metadata(5).get("timeoutDeadline").is_none());
    assert_eq!(
        service.get(&waited.id).unwrap().status,
        ShellStatus::Running
    );
    assert!(env.fake.signals(5).is_empty());
    // The call that started it can be found again.
    let call = ToolCall {
        session_id: "ses_1".into(),
        assistant_message_id: "msg_1".into(),
        call_id: "call_1".into(),
    };
    assert_eq!(
        service.by_tool_call(&call).map(|i| i.id),
        Some(waited.id.clone())
    );
    assert_eq!(
        service.location_of(&waited.id).map(|l| l.directory),
        Some(env.directory.clone())
    );

    env.fake.exit(1, Some(0), None);
    let ended = within("wait running", service.wait(&running.id))
        .await
        .unwrap();
    assert_eq!((ended.status, ended.exit), (ShellStatus::Exited, Some(0)));
    // Its exit reports its location, though this server never created it.
    until(|| {
        env.events.lock().iter().any(|e| matches!(e, ShellEvent::Exited { id, location: Some(l), .. } if *id == running.id && l.directory == env.directory))
    })
    .await;
    // Taking a location back happens once per server.
    let lists = env.fake.ops("list").len();
    service.recover(&env.directory, None, "proj").await;
    assert_eq!(env.fake.ops("list").len(), lists);
}

#[tokio::test]
async fn the_sweep_keeps_a_running_commands_file_and_deletes_a_finished_ones_file_and_forgets_it() {
    let env = env().await;
    let (running, finished, lost_file, old) = {
        let service = env.server();
        let running = create(&service, &env, "running", 0).await;
        let mut done = Vec::new();
        for (id, command) in [(2, "finished"), (3, "lost file"), (4, "old")] {
            let info = create(&service, &env, command, 0).await;
            env.fake.exit(id, Some(0), None);
            service.wait(&info.id).await.unwrap();
            done.push(info);
        }
        let old = done.pop().unwrap();
        let lost = done.pop().unwrap();
        (running, done.pop().unwrap(), lost, old)
    };
    // A finished process whose file was deleted elsewhere, and one that ended more than 7 days ago.
    std::fs::remove_file(&lost_file.file).unwrap();
    let eight_days = 8 * 24 * 60 * 60 * 1000;
    {
        let mut state = env.fake.state.lock();
        let process = state.processes.iter_mut().find(|p| p.id() == 4).unwrap();
        process.info["exited_at"] = json!(crate::util::now_ms() - eight_days);
    }
    let expired = std::time::SystemTime::now() - Duration::from_millis(eight_days);
    let set = |path: &str| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(expired)
            .unwrap()
    };
    set(&running.file);
    set(&finished.file);
    let orphan = Path::new(&running.file).with_file_name("sh_0123456789abORPHANORPHANOR.out");
    std::fs::write(&orphan, "orphan").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&orphan)
        .unwrap()
        .set_modified(expired)
        .unwrap();

    env.server().cleanup_all().await;

    assert!(Path::new(&running.file).exists());
    assert!(!Path::new(&finished.file).exists());
    assert!(!orphan.exists());
    let ids: Vec<u64> = env
        .fake
        .state
        .lock()
        .processes
        .iter()
        .map(|p| p.id())
        .collect();
    assert_eq!(ids, vec![1]);
    // The old process's file is recent, so it stays (the process is forgotten).
    assert!(Path::new(&old.file).exists());
}
