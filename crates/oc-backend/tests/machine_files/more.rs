//! Additional machine-file backend tests (extracted from `machine_files.rs`).

use super::*;

#[tokio::test]
async fn machine_file_read_rejects_a_file_changed_between_probe_and_full_read() {
    let fx = fixture_with_environment(Arc::new(RacingDriver {
        reads: AtomicUsize::new(0),
    }))
    .await;
    enable_machines(&fx);
    let error = fx
        .engine
        .experimental_machine_file_read(
            &ctx(),
            ExperimentalMachineFileReadRequest {
                path: ws_path(&fx, "/hello.txt"),
                ticket: None,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("changed while it was read"));
}

#[tokio::test]
async fn machine_file_list_resolves_symlinks_skips_dangling_and_sorts_dirs_first() {
    let fx = fixture().await;
    enable_machines(&fx);
    let entries = fx
        .engine
        .experimental_machine_file_list(
            &ctx(),
            ExperimentalMachineFileListRequest {
                path: ws_path(&fx, ""),
            },
        )
        .await
        .unwrap();

    let describe: Vec<(String, &'static str)> = entries
        .iter()
        .map(|e| {
            (
                e.path.rsplit('/').next().unwrap().to_string(),
                e.r#type.as_str(),
            )
        })
        .collect();
    // Directories first, then files by path; the dangling symlink is left out entirely,
    // and the good symlink resolves to the file it points at.
    assert_eq!(
        describe,
        vec![
            ("sub".to_string(), "directory"),
            ("hello.txt".to_string(), "file"),
            #[cfg(unix)]
            ("link.txt".to_string(), "file"),
        ]
    );
    assert!(
        entries
            .iter()
            .all(|e| e.path.starts_with(&format!("{}:", fx.workspace))),
        "{entries:?}"
    );
}

#[tokio::test]
async fn machines_stay_disabled_when_only_the_request_location_enables_them() {
    let fx = fixture().await;
    // Enabling `experimental.machines` in the request location's own config does not turn machines
    // on: upstream reads the flag from the base configuration location (`global.config`) only.
    std::fs::write(
        fx.dir.join("opencode.json"),
        r#"{"experimental":{"machines":true}}"#,
    )
    .unwrap();
    let ctx = RequestContext::for_test(&fx.dir.display().to_string());
    let error = fx
        .engine
        .experimental_machine_list(&ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap_err();
    assert_eq!(error.status(), 403, "{error}");
    assert!(
        error.to_string().contains("Machines are disabled"),
        "{error}"
    );
    // File ops gate before path validation too (upstream `parse`): a bad path still gets the
    // 403, not a 400 — pinned by the differential machine-file-list/read cases.
    let error = fx
        .engine
        .experimental_machine_file_list(
            &ctx,
            ExperimentalMachineFileListRequest {
                path: "/tmp".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.status(), 403, "{error}");
    assert!(
        error.to_string().contains("Machines are disabled"),
        "{error}"
    );
}

#[tokio::test]
async fn machine_add_list_remove_round_trip_at_the_backend() {
    let fx = fixture().await;
    // Machine ops are gated behind `experimental.machines` in the server's *base* configuration
    // (upstream `baseConfigMachinesEnabled` reads the location at the global config directory):
    // enable it there, not in the request location's config.
    std::fs::write(
        fx.config.join("opencode.json"),
        r#"{"experimental":{"machines":true}}"#,
    )
    .unwrap();
    let ctx = RequestContext::for_test(&fx.dir.display().to_string());
    let ctx = &ctx;

    let invite = fx
        .engine
        .experimental_machine_add(
            ctx,
            ExperimentalMachineAddRequest {
                body: MachineAddPayload {
                    name: "alpha".into(),
                    reach: vec![MachineReach {
                        r#type: Default::default(),
                        url: "ws://127.0.0.1:4096/api/experimental/machine/link".into(),
                    }],
                    replace: None,
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(invite.name, "alpha");
    assert!(!invite.join.is_empty(), "invite carries a join string");
    // Upstream: explicit URLs come first, with Iroh appended when the home endpoint binds
    // (`handlers/machine.ts` add). Whether the endpoint binds is environment-dependent, so the
    // Iroh item is present only on hosts where binding succeeded.
    assert!(
        matches!(
            invite.reach.first(),
            Some(MachineInviteReachItem::MachineReach(_))
        ),
        "explicit URL reach comes first: {:?}",
        invite.reach
    );
    assert!(
        invite.reach.len() <= 2
            && invite
                .reach
                .get(1)
                .is_none_or(|item| matches!(item, MachineInviteReachItem::Iroh(_))),
        "at most one appended Iroh reach item: {:?}",
        invite.reach
    );

    let listed = fx
        .engine
        .experimental_machine_list(ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        1,
        "listed ids: {:?}",
        listed.iter().map(|m| &m.id).collect::<Vec<_>>()
    );
    assert_eq!(listed[0].id, "alpha");
    assert!(
        matches!(
            listed[0].status,
            oc_server::generated::MachineStatus::Unpaired(_)
        ),
        "a named-but-unpaired machine reports the unpaired status: {:?}",
        listed[0].status
    );

    // Re-adding a still-unpaired machine re-issues the invite (the conflict only bites once a
    // worker has actually paired — that half is proven by the oc-core invite/join e2e).
    let again = fx
        .engine
        .experimental_machine_add(
            ctx,
            ExperimentalMachineAddRequest {
                body: MachineAddPayload {
                    name: "alpha".into(),
                    reach: vec![],
                    replace: None,
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(again.name, "alpha");
    assert_ne!(
        again.join, invite.join,
        "a fresh invite carries a fresh secret"
    );

    fx.engine
        .experimental_machine_remove(
            ctx,
            ExperimentalMachineRemoveRequest {
                name: "alpha".into(),
            },
        )
        .await
        .unwrap();

    let listed = fx
        .engine
        .experimental_machine_list(ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap();
    assert!(listed.is_empty());

    // Removing an unknown machine is an error, not a silent success.
    let err = fx
        .engine
        .experimental_machine_remove(
            ctx,
            ExperimentalMachineRemoveRequest {
                name: "alpha".into(),
            },
        )
        .await;
    assert!(err.is_err());
}
