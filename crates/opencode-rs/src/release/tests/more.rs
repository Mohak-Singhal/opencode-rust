//! Additional release tests (extracted from `release/tests.rs`).

use super::*;

#[cfg(unix)]
#[test]
fn unwritable_directories_are_refused_up_front() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return; // root writes anywhere
    }
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = bin.join("opencode-rs");
    write_exe(&exe, b"x", 0o755);
    assert!(check_writable(&exe, "https://example.test/r").is_ok());
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o555)).unwrap();
    let e = check_writable(&exe, "https://example.test/r").unwrap_err();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(e.title, format!("Cannot replace {}", exe.display()));
    assert!(
        e.detail
            .starts_with(&format!("{} is not writable by this user", bin.display())),
        "{}",
        e.detail
    );
    assert_eq!(
        e.retry,
        "Run sudo opencode-rs upgrade, or download the release from https://example.test/r and replace the binary yourself."
    );
    assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 1);
}

#[tokio::test]
async fn the_check_runs_once_a_day() {
    let gh = MockGitHub::start().await;
    gh.publish(
        "v0.2.0",
        b"x",
        Publish {
            latest: true,
            ..Default::default()
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let g = global(dir.path());
    let src = source(&gh.api, Some("0.1.0+abc"));
    assert_eq!(latest_cached(&g, &src).await, Some(av("0.2.0")));
    assert_eq!(latest_cached(&g, &src).await, Some(av("0.2.0")));
    assert_eq!(gh.hits(&gh.latest_path()), 1);
    let cache = CheckCache::read(&cache_file(&g)).unwrap();
    assert_eq!(
        (cache.latest.as_deref(), cache.failed),
        (Some("v0.2.0"), false)
    );

    // A day later it looks again.
    CheckCache {
        checked: cache.checked - CHECK_INTERVAL.as_millis() as i64,
        ..cache.clone()
    }
    .write(&cache_file(&g));
    gh.publish(
        "v0.3.0",
        b"x",
        Publish {
            latest: true,
            ..Default::default()
        },
    );
    assert_eq!(latest_cached(&g, &src).await, Some(av("0.3.0")));
    assert_eq!(gh.hits(&gh.latest_path()), 2);

    // A failed lookup keeps the last answer and tries again an hour later, not on every start.
    let stale = CheckCache::read(&cache_file(&g)).unwrap();
    CheckCache {
        checked: stale.checked - CHECK_INTERVAL.as_millis() as i64,
        ..stale
    }
    .write(&cache_file(&g));
    gh.set(&gh.latest_path(), Reply::status(500));
    assert_eq!(latest_cached(&g, &src).await, Some(av("0.3.0")));
    assert_eq!(latest_cached(&g, &src).await, Some(av("0.3.0")));
    assert_eq!(gh.hits(&gh.latest_path()), 3);
    assert!(CheckCache::read(&cache_file(&g)).unwrap().failed);
}

#[tokio::test]
async fn notify_or_install_by_policy() {
    let Some(_) = PLATFORM else { return };
    let gh = MockGitHub::start().await;
    gh.publish(
        "v0.2.0",
        &mock_binary("0.2.0+abc1234"),
        Publish {
            latest: true,
            ..Default::default()
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let g = global(dir.path());
    std::fs::create_dir_all(&g.config).unwrap();
    let exe = dir.path().join("bin").join(if cfg!(windows) {
        "opencode-rs.exe"
    } else {
        "opencode-rs"
    });
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"old").unwrap();
    let src = Source {
        exe: Some(exe.clone()),
        ..source(&gh.api, Some("0.1.0+abc"))
    };

    // Default: notify only.
    assert_eq!(
        inspect(&g, &src).await,
        Some(Notice {
            policy: UpdatePolicy::Notify,
            version: av("0.2.0")
        })
    );
    assert_eq!(
        run(&g, &src, |_| panic!("no install")).await,
        Some(Outcome::Available("0.2.0".into()))
    );
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    std::fs::write(
        g.config.join("opencode.json"),
        r#"{ "autoupdate": "notify" }"#,
    )
    .unwrap();
    assert_eq!(
        run(&g, &src, |_| panic!("no install")).await,
        Some(Outcome::Available("0.2.0".into()))
    );

    // Already current, newer than the latest, or a local build: nothing.
    assert_eq!(
        inspect(&g, &source(&gh.api, Some("0.2.0+3.def5678"))).await,
        None
    );
    assert_eq!(inspect(&g, &source(&gh.api, Some("0.3.0+abc"))).await, None);
    let hits = gh.hits(&gh.latest_path());
    assert_eq!(
        inspect(&g, &source(&gh.api, Some("20261027.124153+abc1234"))).await,
        None
    );
    assert_eq!(inspect(&g, &source(&gh.api, None)).await, None);
    // Disabled by the environment or by `autoupdate: false`: no lookup at all.
    let _ = std::fs::remove_file(cache_file(&g));
    assert_eq!(
        inspect(
            &g,
            &Source {
                disabled: true,
                ..src.clone()
            }
        )
        .await,
        None
    );
    std::fs::write(g.config.join("opencode.json"), r#"{ "autoupdate": false }"#).unwrap();
    assert_eq!(inspect(&g, &src).await, None);
    assert_eq!(gh.hits(&gh.latest_path()), hits);

    // `autoupdate: true` installs.
    #[cfg(unix)]
    {
        std::fs::write(g.config.join("opencode.json"), r#"{ "autoupdate": true }"#).unwrap();
        let mut announced = None;
        assert_eq!(
            run(&g, &src, |v| announced = Some(v.to_string())).await,
            Some(Outcome::Installed("0.2.0".into()))
        );
        assert_eq!(announced.as_deref(), Some("0.2.0"));
        assert_eq!(std::fs::read(&exe).unwrap(), mock_binary("0.2.0+abc1234"));
        // The `update` key wins over `autoupdate`.
        std::fs::write(
            g.config.join("opencode.json"),
            r#"{ "autoupdate": true, "update": "notify" }"#,
        )
        .unwrap();
        assert_eq!(
            inspect(&g, &src).await.map(|n| n.policy),
            Some(UpdatePolicy::Notify)
        );
    }
}

#[tokio::test]
async fn check_for_the_update_dialog() {
    let gh = MockGitHub::start().await;
    gh.publish(
        "v0.2.0",
        b"x",
        Publish {
            latest: true,
            ..Default::default()
        },
    );
    assert_eq!(
        check(&source(&gh.api, Some("0.1.0+abc"))).await.unwrap(),
        Some(Outcome::AvailableWithNotes {
            version: "0.2.0".into(),
            notes: None,
        })
    );
    assert_eq!(
        check(&source(&gh.api, Some("0.2.0+abc"))).await.unwrap(),
        None
    );
    assert_eq!(
        check(&source(&gh.api, Some("20261027.124153+abc")))
            .await
            .unwrap(),
        Some(Outcome::Unavailable(LOCAL_BUILD.into()))
    );
    gh.set(&gh.latest_path(), Reply::status(500));
    assert_eq!(
        check(&source(&gh.api, Some("0.1.0+abc")))
            .await
            .unwrap_err()
            .detail,
        "The GitHub API returned HTTP 500."
    );
}

fn mock_binary(build: &str) -> Vec<u8> {
    #[cfg(unix)]
    return mock::fake_binary(build, None);
    #[cfg(not(unix))]
    return build.as_bytes().to_vec();
}
