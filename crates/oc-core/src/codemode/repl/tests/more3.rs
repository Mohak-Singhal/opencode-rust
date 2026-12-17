use super::*;

/// Upstream eviction test (5ddb4ca83c), ported pieces: primary sessions keep the 30m TTL,
/// busy entries are skipped by both sweep and location teardown, and a cell at a new
/// location re-tags the entry so tearing down the old location leaves it warm.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_eviction_primary_busy_and_location_retag() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    let rt = runtime(false);
    seed_session(&t.db, "ses_primary");
    seed_session(&t.db, "ses_busy");
    let run_at = |svc: &Arc<ReplService>, sid: &str, run: &str, loc: &str, code: &str| {
        let fut = svc.run_cell(
            sid,
            None,
            run,
            "full:plain",
            false,
            Some(loc.to_string()),
            rt.clone(),
            code,
            &[],
            None,
        );
        value(&futures::executor::block_on(fut))
    };
    assert_eq!(
        run_at(
            &svc,
            "ses_primary",
            "p1",
            "/project/a\0",
            "const val = 'primary'; val"
        ),
        json!("primary")
    );
    assert_eq!(
        run_at(
            &svc,
            "ses_busy",
            "b1",
            "/project/a\0",
            "const val = 'busy'; val"
        ),
        json!("busy")
    );
    let now = now_ms();
    // Primary sessions survive the subagent TTL; only subagents evict at 5m.
    assert_eq!(svc.sweep_idle(now + SUBAGENT_IDLE_TTL_MS + 1), 0);
    assert!(svc.is_warm("ses_primary"));

    // Moving the primary to locB re-tags it: tearing down locA must leave it warm.
    assert_eq!(
        run_at(&svc, "ses_primary", "p2", "/project/b\0", "val"),
        json!("primary")
    );
    // Mark the busy entry busy (as run_cell_blocking does while its cell runs): both
    // sweep and location teardown must skip it.
    {
        let entry = svc.entries.lock().get("ses_busy").cloned().unwrap();
        entry.state.lock().busy = true;
    }
    assert_eq!(
        svc.forget_location("/project/a"),
        0,
        "busy/idle-at-other-location kept"
    );
    assert!(
        svc.is_warm("ses_primary"),
        "re-tagged primary survives locA teardown"
    );
    assert!(svc.is_warm("ses_busy"), "busy entry survives locA teardown");
    assert_eq!(
        svc.sweep_idle(now + IDLE_TTL_MS + 100_000),
        1,
        "only the idle primary evicts at 30m; busy entry is skipped"
    );
    assert!(!svc.is_warm("ses_primary"));
    assert!(svc.is_warm("ses_busy"));
}

/// Upstream epoch guard (5ddb4ca83c): `forget` bumps the lock epoch, so a cell that was
/// in flight across the forget must not persist its commit over the forgotten state.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_forget_mid_cell_blocks_commit() {
    use tokio::sync::Notify;

    struct WaitHost {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Host for WaitHost {
        fn call(
            &self,
            path: &str,
            _input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let path = path.to_string();
            Box::pin(async move {
                if path != "wait" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                entered.notify_one();
                release.notified().await;
                Ok(Some(json!({"value": 42})))
            })
        }
    }

    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_epoch");
    insert_message(&t.db, "ses_epoch", "msg_epoch", 1);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(WaitHost {
                entered: entered.clone(),
                release: release.clone(),
            }),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let cell_svc = svc.clone();
    let cell_rt = rt.clone();
    let cell = tokio::spawn(async move {
        cell_svc
            .run_cell(
                "ses_epoch",
                Some("msg_epoch"),
                "epoch_run",
                "full:plain",
                false,
                None,
                cell_rt,
                "const x = await tools.wait(); x.value",
                &[],
                None,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cell reaches its wait");
    svc.forget("ses_epoch");
    release.notify_one();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), cell)
        .await
        .expect("cell settles after forget")
        .unwrap();
    assert_eq!(value(&outcome), json!(42), "cell result still delivered");
    let rows: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_epoch'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 0, "forgotten cell's commit must not persist");

    // A fresh cell afterwards commits normally under the new entry's epoch.
    let r = cell_msg(
        &svc,
        "ses_epoch",
        Some("msg_epoch"),
        "epoch_after",
        &rt,
        "const y = 1; y",
        &[],
    );
    assert_eq!(value(&r), json!(1));
    let rows: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_session WHERE session_id = 'ses_epoch'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 1, "post-forget cell persists under the fresh epoch");
}

/// Upstream epoch guard (5ddb4ca83c): a blob write failure during commit bumps the
/// entry epoch, invalidating sibling commits captured under the older epoch. The
/// failure is injected by dropping `codemode_repl_blob`: the sibling's commit
/// spills its cold binding, the flush inside the save transaction fails, the epoch
/// bumps and nothing persists. After the table is restored the next cell commits
/// normally and every persisted blob ref resolves (live keys recomputed per commit).
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_blob_failure_bumps_epoch_and_blocks_sibling_commit() {
    use tokio::sync::Notify;

    struct WaitHost {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Host for WaitHost {
        fn call(
            &self,
            path: &str,
            _input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let path = path.to_string();
            Box::pin(async move {
                if path != "wait" {
                    return Err(ToolCallError::failure("unknown tool"));
                }
                entered.notify_one();
                release.notified().await;
                Ok(Some(json!({"value": 42})))
            })
        }
    }

    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_blobfail");
    for i in 1..=7 {
        insert_message(&t.db, "ses_blobfail", &format!("msg_bf{i}"), i);
    }
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(WaitHost {
                entered: entered.clone(),
                release: release.clone(),
            }),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let visible_seq = |db: &Database| {
        db.with(|c| {
            c.query_row(
                "SELECT visible_seq FROM codemode_repl_session WHERE session_id = 'ses_blobfail'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })
        .unwrap()
        .unwrap_or(-1)
    };
    let epoch = |svc: &ReplService| {
        svc.entries
            .lock()
            .get("ses_blobfail")
            .map(|entry| entry.state.lock().epoch)
            .unwrap_or(0)
    };

    // Cell 1 creates the large binding; cells 2..=5 age it toward the cold set
    // (last_cell 1 + UNLOAD_AFTER_CELLS), so the sibling's commit (cell 6) spills it.
    let r = cell_msg(
        &svc,
        "ses_blobfail",
        Some("msg_bf1"),
        "bf1",
        &rt,
        "const old = 'x'.repeat(20000); old.length",
        &[],
    );
    assert_eq!(value(&r), json!(20000));
    for i in 2..=5 {
        let r = cell_msg(
            &svc,
            "ses_blobfail",
            Some(&format!("msg_bf{i}")),
            &format!("bf{i}"),
            &rt,
            "1",
            &[],
        );
        assert_eq!(value(&r), json!(1));
    }
    assert_eq!(visible_seq(&t.db), 5);
    let epoch_before = epoch(&svc);

    // Sibling cell in flight across the failure (captures the pre-bump epoch).
    let cell_svc = svc.clone();
    let cell_rt = rt.clone();
    let sibling = tokio::spawn(async move {
        cell_svc
            .run_cell(
                "ses_blobfail",
                Some("msg_bf6"),
                "bf_sibling",
                "full:plain",
                false,
                None,
                cell_rt,
                "const w = await tools.wait(); w.value",
                &[],
                None,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("sibling reaches its wait");

    // Inject the blob failure, then let the sibling commit.
    t.db.with(|c| c.execute_batch("DROP TABLE codemode_repl_blob;"))
        .unwrap();
    release.notify_one();
    let sibling_outcome = tokio::time::timeout(std::time::Duration::from_secs(5), sibling)
        .await
        .expect("sibling settles")
        .unwrap();
    assert_eq!(
        value(&sibling_outcome),
        json!(42),
        "sibling result delivered"
    );
    assert_eq!(
        visible_seq(&t.db),
        5,
        "blob-failure commit must not persist over the last good row"
    );
    assert_eq!(
        epoch(&svc),
        epoch_before + 1,
        "blob failure bumps the entry epoch exactly once"
    );

    // Restore the table; the next cell commits normally (fresh epoch captured,
    // live keys recomputed) and every persisted ref resolves to a stored blob.
    t.db.with(|c| {
        c.execute_batch(
            "CREATE TABLE codemode_repl_blob (hash text PRIMARY KEY, bytes integer NOT NULL, data blob NOT NULL);",
        )
    })
    .unwrap();
    let r = cell_msg(
        &svc,
        "ses_blobfail",
        Some("msg_bf7"),
        "bf7",
        &rt,
        "const z = 3; z",
        &[],
    );
    assert_eq!(value(&r), json!(3));
    assert_eq!(visible_seq(&t.db), 7, "post-failure cell persists");
    let dangling: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob_ref r \
                 LEFT JOIN codemode_repl_blob b ON b.hash = r.hash \
                 WHERE r.session_id = 'ses_blobfail' AND b.hash IS NULL",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(dangling, 0, "every persisted blob ref resolves to a blob");
}

/// Deferred blob cleanup (upstream `pendingCleanup`): releasing persisted
/// state while a sibling cell is live on the entry must not delete the
/// exclusively-owned blobs out from under the sibling; deletion flushes when
/// the last run settles.
#[cfg(not(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_repl_release_defers_blob_deletion_while_sibling_live() {
    let t = test_db();
    let svc = ReplService::new(t.db.clone());
    seed_session(&t.db, "ses_defer");
    insert_message(&t.db, "ses_defer", "msg_defer", 1);
    let rt = Arc::new(
        CodeMode::new(
            vec![ToolEntry::Tool(Box::new(
                ToolDef::new("wait", "block", json!({"type": "object", "properties": {}}))
                    .with_output(
                        json!({"type": "object", "properties": {"value": {"type": "number"}}}),
                    )
                    .with_idempotent(true),
            ))],
            Arc::new(PingHost),
            vec![],
            ExecutionLimits::default(),
        )
        .unwrap(),
    );
    let r = cell_msg(
        &svc,
        "ses_defer",
        Some("msg_defer"),
        "defer1",
        &rt,
        "var old = 'x'.repeat(600000); old.length",
        &[],
    );
    assert_eq!(value(&r), json!(600000));
    let hash: String =
        t.db.with(|c| {
            c.query_row(
                "SELECT hash FROM codemode_repl_blob_ref WHERE session_id = 'ses_defer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let blob_exists = |db: &Database| {
        db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob WHERE hash = ?1",
                params![hash],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap()
    };
    assert_eq!(blob_exists(&t.db), 1, "seed cell spills old to a blob");

    // Simulate a sibling cell live on the entry across the release.
    let entry = svc.entries.lock().get("ses_defer").cloned().unwrap();
    entry.active_runs.lock().insert("ghost_sibling".to_string());
    {
        let mut st = entry.state.lock();
        st.active_runs.insert("ghost_sibling".to_string());
        st.busy = true;
    }
    svc.release_session("ses_defer");
    let refs: i64 =
        t.db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM codemode_repl_blob_ref WHERE session_id = 'ses_defer'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .unwrap();
    assert_eq!(refs, 0, "refs are deleted immediately");
    assert_eq!(
        blob_exists(&t.db),
        1,
        "blob deletion deferred while the sibling is live"
    );

    // Sibling settles: flush runs and the orphan blob is deleted.
    entry.active_runs.lock().remove("ghost_sibling");
    super::store::flush_pending_blob_deletes(&t.db, &entry);
    assert_eq!(blob_exists(&t.db), 0, "deferred blob deleted after settle");
}
