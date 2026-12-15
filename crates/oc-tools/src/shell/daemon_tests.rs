//! `shell-daemon.test.ts` (2.3.1): the shell service on the process daemon, against the in-process fake
//! (`oc_persistent_pty::testing`). Each `server()` is a server of its own over the same daemon, as a restart is.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use oc_persistent_pty::testing::FakeDaemon;
use oc_persistent_pty::{BinaryFn, Options, PersistentPty};
use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellStatus};
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::daemon::{LOST, Placement, ToolCall};
use super::service::{ShellEvent, ShellService};
use crate::host::ShellInvocation;

mod more;

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    directory: String,
    fake: Arc<FakeDaemon>,
    pty: PersistentPty,
    events: Arc<Mutex<Vec<ShellEvent>>>,
}

fn no_spawn() -> BinaryFn {
    Arc::new(|| Box::pin(async { Err("spawning disabled in tests".to_string()) }))
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    let directory = root.join("project");
    std::fs::create_dir_all(&directory).unwrap();
    let fake = FakeDaemon::start(root.join("root/inherited")).await;
    let mut global = oc_util::Global::resolve();
    global.state = root.join("state");
    global.bin = root.join("bin");
    let pty = PersistentPty::new(
        &global,
        Options {
            root: Some(root.join("root")),
            handoff: Some(fake.handoff()),
            binary: Some(no_spawn()),
            ..Default::default()
        },
    )
    .await;
    Env {
        _dir: dir,
        data,
        directory: directory.to_string_lossy().into_owned(),
        fake,
        pty,
        events: Arc::default(),
    }
}

impl Env {
    /// A server of its own over the shared daemon (a restart builds a new one).
    fn server(&self) -> Arc<ShellService> {
        let events = self.events.clone();
        let service = ShellService::new(
            self.data.clone(),
            Some(Arc::new(move |event| events.lock().push(event))),
        );
        service.attach_daemon(self.pty.clone());
        service
    }

    fn placement(&self, directory: &str) -> Placement {
        Placement {
            project_id: "proj".into(),
            directory: directory.into(),
            ..Default::default()
        }
    }

    fn created(&self) -> Vec<Value> {
        self.fake.ops("create_pipe")
    }

    fn metadata(&self, id: u64) -> Value {
        self.fake
            .process(id)
            .map(|p| p["pipe"]["metadata"].clone())
            .unwrap_or(Value::Null)
    }
}

fn invocation(command: &str, timeout: u64) -> ShellInvocation {
    ShellInvocation {
        command: command.into(),
        cwd: String::new(),
        timeout,
        shell: "/bin/sh".into(),
        env: HashMap::new(),
    }
}

async fn create(service: &Arc<ShellService>, env: &Env, command: &str, timeout: u64) -> ShellInfo {
    service
        .create(
            &invocation(command, timeout),
            Metadata::new(),
            &env.placement(&env.directory),
        )
        .await
        .unwrap()
}

async fn until(check: impl Fn() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("condition never held");
}

/// Fails instead of hanging when `future` does not end within 10 s.
async fn within<T>(label: &str, future: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(10), future).await {
        Ok(value) => value,
        Err(_) => panic!("{label} did not end"),
    }
}

fn lines(count: usize) -> String {
    (1..=count).map(|i| format!("line {i}\n")).collect()
}

#[tokio::test]
async fn runs_a_command_with_the_servers_environment_an_absolute_cwd_and_its_metadata() {
    let env = env().await;
    std::fs::create_dir_all(Path::new(&env.directory).join("sub")).unwrap();
    let service = env.server();
    let mut run = invocation("echo hi", 60_000);
    run.cwd = "sub".into();
    run.env = [
        ("TERM".to_string(), "xterm-256color".to_string()),
        ("OPENCODE_TERMINAL".to_string(), "1".to_string()),
    ]
    .into();
    let metadata: Metadata = json!({"sessionID": "ses_test"})
        .as_object()
        .cloned()
        .unwrap();
    let info = service
        .create(&run, metadata, &env.placement(&env.directory))
        .await
        .unwrap();
    let request = env.created().pop().unwrap();
    let cwd = Path::new(&env.directory)
        .join("sub")
        .to_string_lossy()
        .into_owned();
    assert_eq!(request["program"], "/bin/sh");
    assert_eq!(request["args"], json!(["-c", "echo hi"]));
    assert_eq!(request["cwd"], cwd);
    assert_eq!(request["output_path"], info.file);
    assert_eq!(request["group_id"], "proj");
    assert_eq!(
        request["env"],
        json!({"TERM": "xterm-256color", "OPENCODE_TERMINAL": "1"})
    );
    let stored = &request["metadata"];
    assert_eq!(
        (
            stored["id"].as_str(),
            stored["command"].as_str(),
            stored["shell"].as_str()
        ),
        (Some(info.id.as_str()), Some("echo hi"), Some("/bin/sh"))
    );
    assert_eq!(stored["location"], json!({"directory": env.directory}));
    assert_eq!(stored["metadata"], json!({"sessionID": "ses_test"}));
    assert!(stored["timeoutDeadline"].is_u64(), "{stored}");
    assert!(stored.get("toolCall").is_none() && stored.get("stopReason").is_none());
    assert_eq!(
        (info.status, info.pid, info.cwd.as_str()),
        (ShellStatus::Running, Some(1001), cwd.as_str())
    );
    assert!(
        info.file
            .starts_with(&env.data.join("shell/proj").to_string_lossy().into_owned())
    );
    // `shell.created` names the location and carries the daemon's pid.
    assert!(
        matches!(&env.events.lock()[0], ShellEvent::Created { info: created, location: Some(l) } if created.pid == Some(1001) && l.directory == env.directory)
    );

    env.fake.output(1, "first\nsecond");
    let page = service.output(&info.id, None, None).unwrap();
    assert_eq!(
        (page.output.as_str(), page.cursor, page.size, page.truncated),
        ("first\nsecond", 12, 12, false)
    );
    let page = service.output(&info.id, Some(6), Some(3)).unwrap();
    assert_eq!((page.output.as_str(), page.cursor), ("sec", 9));
    assert_eq!(
        service
            .output(&info.id, Some(u64::MAX >> 11), None)
            .unwrap()
            .cursor,
        12
    );
    assert_eq!(
        service
            .list()
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>(),
        vec![info.id.clone()]
    );

    env.fake.exit(1, Some(0), None);
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(
        (result.info.status, result.info.exit),
        (ShellStatus::Exited, Some(0))
    );
    assert!(result.info.time.completed.is_some());
    assert_eq!(result.capture.unwrap().output, "first\nsecond");
    assert!(service.list().is_empty());
}

#[tokio::test]
async fn pages_shell_output_at_utf8_boundaries_with_byte_cursors() {
    let env = env().await;
    let service = env.server();
    let info = create(&service, &env, "pages", 0).await;
    let prefix = "a".repeat(65535);
    for c in ["é", "€", "😀"] {
        let text = format!("{prefix}{c}\u{FEFF}z");
        std::fs::write(&info.file, &text).unwrap();
        let page = service.output(&info.id, None, None).unwrap();
        assert_eq!(
            (page.cursor, page.size),
            (prefix.len() as u64, text.len() as u64)
        );
        let rest = service.output(&info.id, Some(page.cursor), None).unwrap();
        assert_eq!(format!("{}{}", page.output, rest.output), text);
        let tiny = service
            .output(&info.id, Some(page.cursor), Some(1))
            .unwrap();
        assert_eq!(
            (tiny.output.as_str(), tiny.cursor),
            (c, page.cursor + c.len() as u64)
        );
        assert_eq!(
            service
                .output(&info.id, Some(page.cursor + 1), None)
                .unwrap()
                .output,
            "\u{FEFF}z"
        );
    }
}

#[tokio::test]
async fn counts_lines_like_the_spawner_and_reads_only_what_reached_the_file_after_a_write_error() {
    let env = env().await;
    let service = env.server();
    let long = create(&service, &env, "long", 0).await;
    env.fake.output(1, &lines(3000));
    env.fake.exit(1, Some(0), None);
    let capture = service.result(&long, 2000, 51200).await.capture.unwrap();
    assert!(capture.output.ends_with(&format!(
        "line 3000\n\n[showing lines 1001-3000 of 3000; full output saved to {}]",
        long.file
    )));

    let failed = create(&service, &env, "failed", 0).await;
    env.fake.output(2, "kept\n");
    env.fake.fail(2, "No space left on device");
    env.fake.output(2, "lost\n");
    env.fake.exit(2, Some(1), None);
    let result = service.result(&failed, 2000, 51200).await;
    assert_eq!(
        (result.info.status, result.info.exit),
        (ShellStatus::Exited, Some(1))
    );
    assert_eq!(
        result.capture.unwrap().output,
        format!(
            "kept\n\n[output file {} stopped early: No space left on device]",
            failed.file
        )
    );

    // A single line longer than the window is sized from the file, which the daemon does not track.
    let wide = create(&service, &env, "wide", 0).await;
    env.fake
        .output(3, &format!("short\n{}\n", "x".repeat(60 * 1024)));
    env.fake.exit(3, Some(0), None);
    assert!(
        service
            .result(&wide, 2000, 51200)
            .await
            .capture
            .unwrap()
            .output
            .ends_with(&format!(
                "\n\n[showing the last 50 KB of line 2 (60 KB); full output saved to {}]",
                wide.file
            ))
    );
}

#[tokio::test]
async fn bounds_what_it_reads_to_number_lines_the_daemon_has_not_counted_yet() {
    let env = env().await;
    let service = env.server();
    let now = Some(Duration::ZERO);
    // Still running, so the daemon has not reported a line count, and the file is too big to count quickly.
    let big = create(&service, &env, "big", 0).await;
    env.fake.output(
        1,
        &format!("{}\n{}", "y".repeat(17 * 1024 * 1024), lines(10)),
    );
    let output = service
        .result_within(&big, now, 2000, 51200)
        .await
        .capture
        .unwrap()
        .output;
    assert!(output.ends_with(&format!(
        "line 10\n\n[showing the last 10 lines; full output saved to {}]",
        big.file
    )));

    // A cut-off line that started too far back to look for, with or without a final newline.
    for (id, end) in [(2, ""), (3, "\n")] {
        let wide = create(&service, &env, "wide", 0).await;
        env.fake
            .output(id, &format!("short\n{}{end}", "x".repeat(2 * 1024 * 1024)));
        let output = service
            .result_within(&wide, now, 2000, 51200)
            .await
            .capture
            .unwrap()
            .output;
        assert!(
            output.ends_with(&format!(
                "\n\n[showing the last 50 KB of line 2 (over 1024 KB); full output saved to {}]",
                wide.file
            )),
            "{}",
            &output[output.len() - 200..]
        );
    }
}

#[tokio::test]
async fn reports_a_command_lost_with_the_daemon_as_killed_with_what_it_wrote() {
    let env = env().await;
    let service = env.server();
    let info = create(&service, &env, "work", 0).await;
    env.fake.output(1, "partial\n");
    until(|| env.fake.waiters(1) > 0).await;
    env.fake.drop_waiters(1);
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(result.info.status, ShellStatus::Killed);
    let capture = result.capture.unwrap();
    assert_eq!(
        (capture.output.as_str(), capture.killed.as_deref()),
        ("partial\n", Some(LOST))
    );
    // The notice says why.
    assert_eq!(
        super::result::notice(
            &super::result::output(&ShellResult::of(&info, capture)),
            None
        )
        .as_deref(),
        Some(LOST)
    );
}

struct ShellResult;
impl ShellResult {
    fn of(info: &ShellInfo, capture: super::result::Capture) -> super::result::ShellResult {
        super::result::ShellResult {
            info: info.clone(),
            capture: Some(capture),
        }
    }
}

#[tokio::test]
async fn records_successful_and_failed_exits_without_signalling_a_finished_command() {
    let env = env().await;
    let service = env.server();
    let succeeded = create(&service, &env, "serve & exit 0", 0).await;
    let failed = create(&service, &env, "serve & exit 3", 0).await;
    until(|| env.fake.waiters(1) > 0 && env.fake.waiters(2) > 0).await;
    env.fake.exit(1, Some(0), None);
    env.fake.exit(2, Some(3), None);
    let ended = service.wait(&failed.id).await.unwrap();
    assert_eq!((ended.status, ended.exit), (ShellStatus::Exited, Some(3)));
    assert_eq!(service.wait(&succeeded.id).await.unwrap().exit, Some(0));
    assert!(env.fake.signals(1).is_empty() && env.fake.signals(2).is_empty());
}

#[tokio::test]
async fn fails_a_command_the_daemon_rejected_instead_of_spawning_it() {
    let env = env().await;
    env.fake.state.lock().fail_create = Some("output path is a symlink".into());
    let service = env.server();
    let error = service
        .create(
            &invocation("echo hi", 0),
            Metadata::new(),
            &env.placement(&env.directory),
        )
        .await
        .unwrap_err();
    assert_eq!(error, "output path is a symlink");
    assert!(service.list().is_empty());
}

#[tokio::test]
async fn spawns_when_the_daemon_is_unavailable_or_the_location_is_remote() {
    let env = env().await;
    let service = env.server();
    // A remote workspace never uses the daemon.
    let mut remote = env.placement(&env.directory);
    remote.workspace_id = Some("wrk_1".into());
    let mut run = invocation("echo remote", 0);
    run.cwd = env.directory.clone();
    let info = service
        .create(&run, Metadata::new(), &remote)
        .await
        .unwrap();
    assert_eq!(service.wait(&info.id).await.unwrap().exit, Some(0));
    assert!(env.created().is_empty());
    // A daemon that cannot be reached: spawned instead, once the daemon says so.
    env.fake.close();
    let fresh = PersistentPty::new(
        &{
            let mut g = oc_util::Global::resolve();
            g.state = env.data.join("state2");
            g
        },
        Options {
            root: Some(env.data.join("root2")),
            binary: Some(no_spawn()),
            ..Default::default()
        },
    )
    .await;
    let spawning = ShellService::new(env.data.clone(), None);
    spawning.attach_daemon(fresh);
    let info = spawning
        .create(
            &invocation("echo spawned", 0),
            Metadata::new(),
            &env.placement(&env.directory),
        )
        .await
        .unwrap();
    let result = spawning.result(&info, 2000, 51200).await;
    assert_eq!(result.capture.unwrap().output, "spawned\n");
    assert_eq!(result.info.cwd, env.directory);
}
