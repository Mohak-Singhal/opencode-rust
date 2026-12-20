//! Unit tests for `ShellService` (Unix: they run real shell commands).

use oc_schema::Metadata;

use super::*;
use crate::host::ShellInvocation;

fn invocation(command: &str, cwd: &Path, timeout: u64) -> ShellInvocation {
    ShellInvocation {
        command: command.into(),
        cwd: cwd.to_string_lossy().into_owned(),
        timeout,
        shell: "/bin/sh".into(),
        env: std::env::vars().collect(),
    }
}

#[tokio::test]
async fn runs_and_captures() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let info = service
        .spawn(
            &invocation("echo hi; echo err 1>&2; exit 3", dir.path(), 0),
            Metadata::new(),
            "proj",
        )
        .await
        .unwrap();
    assert!(info.id.starts_with("sh_"));
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(result.info.status, ShellStatus::Exited);
    assert_eq!(result.info.exit, Some(3));
    let capture = result.capture.unwrap();
    assert_eq!(capture.output, "hi\nerr\n");
    assert!(!capture.truncated);
}

/// stdout and stderr written back to back keep their order (they share one pipe).
#[tokio::test]
async fn interleaved_stdout_and_stderr_keep_their_order() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let script = "i=0; while [ $i -lt 300 ]; do echo out$i; echo err$i 1>&2; i=$((i+1)); done";
    let info = service
        .spawn(&invocation(script, dir.path(), 0), Metadata::new(), "p")
        .await
        .unwrap();
    let result = service.result(&info, 5000, 1 << 20).await;
    let expected: String = (0..300).map(|i| format!("out{i}\nerr{i}\n")).collect();
    assert_eq!(result.capture.unwrap().output, expected);
}

#[tokio::test]
async fn times_out() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let info = service
        .spawn(
            &invocation("echo start; sleep 5", dir.path(), 200),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(result.info.status, ShellStatus::Timeout);
    assert_eq!(result.capture.unwrap().output, "start\n");
    // #62141: a timeout still records how the killed process exited.
    assert_eq!(
        (result.info.exit, result.info.signal.as_deref()),
        (None, Some("SIGTERM"))
    );
}

/// tool-shell.test.ts truncation cases (#62141) through the real output file, stdout and stderr together.
#[tokio::test]
async fn truncated_capture_counts_whole_lines() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let lines: Vec<String> = (1..=10)
        .map(|i| format!("{i}{}", "x".repeat(10 * 1024 - i.to_string().len())))
        .collect();
    std::fs::write(dir.path().join("long.txt"), lines.join("\n") + "\n").unwrap();
    std::fs::write(
        dir.path().join("line.txt"),
        format!("head\n{}", "x".repeat(200 * 1024)),
    )
    .unwrap();
    let info = service
        .spawn(
            &invocation("cat long.txt", dir.path(), 0),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let capture = service.result(&info, 2000, 51200).await.capture.unwrap();
    assert!(capture.output.starts_with("7xxx"));
    assert!(capture.output.contains(&format!(
        "{}\n\n[showing lines 7-10 of 10; full output saved to ",
        lines[9]
    )));
    let info = service
        .spawn(
            &invocation("cat line.txt 1>&2", dir.path(), 0),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let capture = service.result(&info, 2000, 51200).await.capture.unwrap();
    assert!(
        capture
            .output
            .starts_with(&format!("{}\n\n", "x".repeat(51200)))
    );
    assert!(
        capture
            .output
            .contains("[showing the last 50 KB of line 2 (200 KB); full output saved to ")
    );
}

/// shell.test.ts "passes an unmatched zsh glob through to the command" (#62141).
#[tokio::test]
async fn zsh_passes_unmatched_globs_through() {
    let Some(zsh) = crate::util::which("zsh", None) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let mut run = invocation("echo opencode-missing-*.nope; echo after", dir.path(), 0);
    run.shell = zsh.to_string_lossy().into_owned();
    let info = service.spawn(&run, Metadata::new(), "p").await.unwrap();
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(
        (result.capture.unwrap().output.as_str(), result.info.exit),
        ("opencode-missing-*.nope\nafter\n", Some(0))
    );
}

#[tokio::test]
async fn removal_reports_killed() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let info = service
        .spawn(&invocation("sleep 5", dir.path(), 0), Metadata::new(), "p")
        .await
        .unwrap();
    let s2 = service.clone();
    let id = info.id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        s2.remove(&id).unwrap();
    });
    let result = service.result(&info, 2000, 51200).await;
    assert_eq!(result.info.status, ShellStatus::Killed);
    assert!(result.capture.is_none());
}

// ce15cd882: removing a running command publishes its exit as killed before the deletion; an exited one
// only publishes the deletion.
#[tokio::test]
async fn removal_publishes_killed_before_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let events: Arc<Mutex<Vec<ShellEvent>>> = Arc::default();
    let sink = events.clone();
    let service = ShellService::new(
        dir.path().to_path_buf(),
        Some(Arc::new(move |e| sink.lock().push(e))),
    );
    let running = service
        .spawn(&invocation("sleep 5", dir.path(), 0), Metadata::new(), "p")
        .await
        .unwrap();
    service.remove(&running.id).unwrap();
    let done = service
        .spawn(&invocation("true", dir.path(), 0), Metadata::new(), "p")
        .await
        .unwrap();
    service.wait(&done.id).await.unwrap();
    service.remove(&done.id).unwrap();
    let kinds: Vec<String> = events
        .lock()
        .iter()
        .map(|e| match e {
            ShellEvent::Created { info, .. } => format!("created {}", info.id == running.id),
            ShellEvent::Exited { id, status, .. } => {
                format!("exited {} {status:?}", *id == running.id)
            }
            ShellEvent::Deleted { id, .. } => format!("deleted {}", *id == running.id),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "created true",
            "exited true Killed",
            "deleted true",
            "created false",
            "exited false Exited",
            "deleted false"
        ]
    );
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A killed descendant may briefly remain as a zombie reparented to
    // init. It is no longer running, even though signal 0 still sees it.
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status"))
        && status
            .lines()
            .any(|line| line.starts_with("State:") && line.contains('Z'))
    {
        return false;
    }
    true
}

fn read_pid(path: &Path) -> i32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "command never wrote {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn shutdown_without_running_commands_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    assert_eq!(service.shutdown().await, 0);
    assert_eq!(service.shutdown().await, 0);
}

#[tokio::test]
async fn shutdown_kills_every_running_command_and_their_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let pid = dir.path().join("pid");
    let child_pid = dir.path().join("child-pid");
    let first = service
        .spawn(
            &invocation(
                &format!("echo $$ > {}; exec sleep 30", pid.display()),
                dir.path(),
                0,
            ),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let second = service
        .spawn(
            &invocation(
                &format!("sleep 30 & echo $! > {}; wait", child_pid.display()),
                dir.path(),
                0,
            ),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let first_pid = read_pid(&pid);
    let nested_pid = read_pid(&child_pid);
    assert!(pid_alive(first_pid));
    assert!(pid_alive(nested_pid));

    assert_eq!(service.shutdown().await, 2);
    assert_eq!(service.get(&first.id).unwrap().status, ShellStatus::Killed);
    assert_eq!(service.get(&second.id).unwrap().status, ShellStatus::Killed);
    // shutdown() returns once the direct children exit; a descendant that
    // received the group SIGTERM may not have been scheduled to act on it
    // yet under load. Poll briefly (bounded) instead of asserting instantly.
    let assert_dead = |pid: i32, what: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while pid_alive(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "{what} {pid} survived shutdown"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    assert_dead(first_pid, "direct command");
    assert_dead(nested_pid, "nested command");
    // Safe to call more than once, and nothing is left to stop.
    assert_eq!(service.shutdown().await, 0);
}

#[tokio::test]
async fn shutdown_escalates_after_the_grace_period() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let pid = dir.path().join("pid");
    let info = service
        .spawn(
            &invocation(
                &format!(
                    "trap '' TERM; echo $$ > {}; while :; do sleep 1; done",
                    pid.display()
                ),
                dir.path(),
                0,
            ),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let child = read_pid(&pid);
    let started = std::time::Instant::now();
    assert_eq!(service.shutdown().await, 1);
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "shutdown returned before the SIGKILL grace period"
    );
    assert_eq!(service.get(&info.id).unwrap().status, ShellStatus::Killed);
    assert!(!pid_alive(child), "a TERM-ignoring command survived");
}

// 3bdab634e: a timed-out command reports its terminal status (and keeps the time it timed out) only once
// output capture is complete, and retiming it after the end is ignored.
#[tokio::test]
async fn timeout_is_recorded_when_the_command_ends() {
    let dir = tempfile::tempdir().unwrap();
    let service = ShellService::new(dir.path().to_path_buf(), None);
    let info = service
        .spawn(
            &invocation("echo start; sleep 5", dir.path(), 100),
            Metadata::new(),
            "p",
        )
        .await
        .unwrap();
    let ended = service.wait(&info.id).await.unwrap();
    assert_eq!(ended.status, ShellStatus::Timeout);
    assert!(ended.time.completed.is_some());
    assert_eq!(
        service.timeout(&info.id, 60_000).unwrap().status,
        ShellStatus::Timeout
    );
    assert_eq!(service.get(&info.id).unwrap(), ended);
}
