use super::*;

/// The capture of a whole file `content` (as the service reads it), with its line starts tracked.
fn capture_of(content: &[u8], max_lines: usize, max_bytes: usize) -> Capture {
    let mut line_starts = [0u64; 2];
    for (index, byte) in content.iter().enumerate() {
        if *byte == b'\n' {
            line_starts = [line_starts[1], index as u64 + 1];
        }
    }
    let written = Written {
        size: content.len() as u64,
        newlines: content.iter().filter(|b| **b == b'\n').count() as u64,
        line_starts,
    };
    let before = capture_start(written.size, max_bytes).saturating_sub(1) as usize;
    capture_tail(&content[before..], written, max_lines, max_bytes, "/f")
}

#[test]
fn tail_truncation() {
    assert_eq!(
        capture_of(b"a\nb\n", 2000, 51200),
        Capture {
            output: "a\nb\n".into(),
            truncated: false,
            killed: None
        }
    );
    assert_eq!(
        capture_of(b"", 2000, 51200),
        Capture {
            output: String::new(),
            truncated: false,
            killed: None
        }
    );
    let c = capture_of(b"1\n2\n3\n4\n", 2, 51200);
    assert_eq!(
        c,
        Capture {
            output: "3\n4\n\n[showing lines 3-4 of 4; full output saved to /f]".into(),
            truncated: true,
            killed: None
        }
    );
    // A window that starts on a line boundary keeps its first line.
    let c = capture_of(b"aaaa\nx\ny", 2000, 3);
    assert_eq!(
        c.output,
        "x\ny\n\n[showing lines 2-3 of 3; full output saved to /f]"
    );
    // One that starts mid-line drops the partial line so the numbers stay exact.
    let c = capture_of(b"aaaa\nbbx\ny", 2000, 3);
    assert_eq!(
        c.output,
        "y\n\n[showing lines 3-3 of 3; full output saved to /f]"
    );
}

/// tool-shell.test.ts "drops the partial first line so the truncation note counts only whole lines" (#62141).
#[test]
fn drops_the_partial_first_line() {
    let lines: Vec<String> = (1..=10)
        .map(|i| format!("{i}{}", "x".repeat(10 * 1024 - i.to_string().len())))
        .collect();
    let c = capture_of((lines.join("\n") + "\n").as_bytes(), 2000, 51200);
    assert!(c.output.starts_with("7xxx"));
    assert!(c.output.contains(&format!(
        "{}\n\n[showing lines 7-10 of 10; full output saved to ",
        lines[9]
    )));
    assert!(c.truncated);
}

/// "says how much of a single long line is shown".
#[test]
fn sizes_a_single_long_line() {
    let content = format!("head\n{}", "x".repeat(200 * 1024));
    let c = capture_of(content.as_bytes(), 2000, 51200);
    assert!(c.output.starts_with(&format!("{}\n\n", "x".repeat(51200))));
    assert!(
        c.output
            .ends_with("[showing the last 50 KB of line 2 (200 KB); full output saved to /f]")
    );
    // "puts the exit status after the truncation marker": a newline-terminated line of 51 KB.
    let content = format!("{}\n", "y".repeat(52 * 1024));
    let c = capture_of(content.as_bytes(), 2000, 51200);
    assert!(
        c.output
            .ends_with("[showing the last 50 KB of line 1 (52 KB); full output saved to /f]"),
        "{}",
        &c.output[51200..]
    );
    assert_eq!(
        (
            format_size(1536 * 1024),
            format_size(1280 * 1024),
            format_size(3 * 1024 * 1024 + 1)
        ),
        ("1.5 MB".into(), "1.3 MB".into(), "3.0 MB".into())
    );
    assert_eq!(
        (format_size(511), format_size(512), format_size(1024 * 1024)),
        ("0 KB".into(), "1 KB".into(), "1024 KB".into())
    );
}

/// "starts the truncated view on a whole UTF-8 character".
#[test]
fn starts_on_a_whole_character() {
    let content = format!("{}€{}", "a".repeat(100), "b".repeat(51200 - 1));
    let c = capture_of(content.as_bytes(), 2000, 51200);
    assert!(
        c.output
            .starts_with(&format!("{}\n\n", "b".repeat(51200 - 1)))
    );
    assert!(!c.output.contains('\u{FFFD}'));
}

/// "numbers lines exactly when the line limit truncates".
#[test]
fn numbers_lines_exactly() {
    let lines: Vec<String> = (1..=2500).map(|i| format!("line {i}")).collect();
    let c = capture_of((lines.join("\n") + "\n").as_bytes(), 2000, 51200);
    assert!(c.output.starts_with("line 501\n"));
    assert!(
        c.output
            .contains("line 2500\n\n[showing lines 501-2500 of 2500; full output saved to ")
    );
}

/// tool-shell.test.ts "formats exit notices" (#62141).
#[test]
fn notices() {
    let out = |exit: Option<i64>, signal: Option<&str>, timeout: bool| Output {
        exit,
        signal: signal.map(String::from),
        timeout: timeout.then_some(true),
        ..Default::default()
    };
    assert_eq!(
        notice(&out(Some(7), None, false), None).unwrap(),
        "Exit code: 7"
    );
    assert_eq!(
        notice(&out(Some(143), None, false), None).unwrap(),
        "Exit code: 143"
    );
    assert_eq!(
        notice(&out(None, Some("SIGTERM"), false), None).unwrap(),
        "Exit code: 143 (SIGTERM)"
    );
    assert_eq!(
        notice(&out(None, Some("SIGKILL"), false), None).unwrap(),
        "Exit code: 137 (SIGKILL)"
    );
    assert_eq!(
        notice(&out(None, Some("SIGNOPE"), false), None).unwrap(),
        "Exit code: unknown"
    );
    assert_eq!(
        notice(&out(None, Some("SIGTERM"), true), Some(120_000)).unwrap(),
        "Command timed out after 120 seconds. If it needs longer and isn't waiting for input, rerun with a larger timeout.\nExit code: 143 (SIGTERM)"
    );
    assert_eq!(
        notice(&out(None, None, true), None).unwrap(),
        "Command timed out. If it needs longer and isn't waiting for input, rerun with a larger timeout.\nExit code: unknown"
    );
    assert_eq!(
        notice(&out(None, None, true), Some(50)).unwrap(),
        "Command timed out after 0.05 seconds. If it needs longer and isn't waiting for input, rerun with a larger timeout.\nExit code: unknown"
    );
    assert!(notice(&out(Some(0), None, false), None).is_none());
    assert_eq!(
        (signal_name(15), signal_name(9), signal_number("SIGTERM")),
        ("SIGTERM".to_string(), "SIGKILL".to_string(), Some(15))
    );
    let n = notification("sh_1", Some("sh_1"), "ls", "completed", "out", None);
    assert_eq!(
        n.text,
        "<background-result kind=\"shell\" id=\"sh_1\" state=\"completed\" command=\"ls\">\nout\n</background-result>"
    );
}
// shell-result.test.ts (2.3.0): `ShellResult.interrupted`.
fn stopped_info(status: ShellStatus) -> ShellInfo {
    ShellInfo {
        id: "sh_result".into(),
        status,
        command: "work".into(),
        cwd: "/tmp".into(),
        shell: "/bin/sh".into(),
        file: "/tmp/sh_result.out".into(),
        pid: None,
        exit: None,
        signal: None,
        metadata: Metadata::new(),
        time: oc_schema::message::ShellTime {
            started: 0,
            completed: Some(1),
        },
    }
}

#[test]
fn interrupted_names_the_output_file_and_the_shell_even_when_the_output_fits() {
    let result = ShellResult {
        info: stopped_info(ShellStatus::Killed),
        capture: Some(Capture {
            output: "partial\n".into(),
            truncated: false,
            killed: None,
        }),
    };
    assert_eq!(
        interrupted(&result),
        Interrupted {
            output: "partial".into(),
            notice: "[full output saved to /tmp/sh_result.out]\n\nCommand interrupted by the user (shell ID: sh_result).".into(),
            message: "partial\n\n[full output saved to /tmp/sh_result.out]\n\nCommand interrupted by the user (shell ID: sh_result).".into(),
        }
    );
}

#[test]
fn interrupted_keeps_a_truncated_tails_own_notice() {
    let output = "tail\n\n[showing lines 9-10 of 10; full output saved to /tmp/sh_result.out]";
    let result = ShellResult {
        info: stopped_info(ShellStatus::Killed),
        capture: Some(Capture {
            output: output.into(),
            truncated: true,
            killed: None,
        }),
    };
    assert_eq!(
        interrupted(&result),
        Interrupted {
            output: output.into(),
            notice: "Command interrupted by the user (shell ID: sh_result).".into(),
            message: format!("{output}\n\nCommand interrupted by the user (shell ID: sh_result)."),
        }
    );
}

#[test]
fn no_output_names_the_exit_code_only_on_success() {
    assert_eq!(no_output(Some(0)), "(no output, exit code 0)");
    assert_eq!(no_output(Some(1)), "(no output)");
    assert_eq!(no_output(None), "(no output)");
}

#[test]
fn interrupted_says_once_there_was_no_output_and_that_a_command_still_stopping_is_not_done() {
    let result = ShellResult {
        info: stopped_info(ShellStatus::Running),
        capture: Some(Capture {
            output: String::new(),
            truncated: false,
            killed: None,
        }),
    };
    let notice = "[no output; output file: /tmp/sh_result.out]\n\nCommand interrupted by the user (shell ID: sh_result); it is still being stopped.";
    assert_eq!(
        interrupted(&result),
        Interrupted {
            output: String::new(),
            notice: notice.into(),
            message: notice.into()
        }
    );
}
