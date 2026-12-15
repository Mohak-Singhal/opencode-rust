//! Shell result text (`core/src/shell/result.ts`).

use oc_schema::Metadata;
use oc_schema::message::{ShellInfo, ShellStatus};
use serde_json::{Value, json};

pub const MISSING: &str = "Shell command output is no longer available.";

/// `ShellResult.noOutput(exit)`: what the model reads for a command that
/// printed nothing; the capture itself stays empty.
pub fn no_output(exit: Option<i64>) -> String {
    if exit == Some(0) {
        "(no output, exit code 0)".to_string()
    } else {
        "(no output)".to_string()
    }
}

/// Captured tail (`capture`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capture {
    pub output: String,
    pub truncated: bool,
    /// Why a command was killed when no exit code or signal of its own tells, e.g. the process daemon stopped.
    pub killed: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShellResult {
    pub info: ShellInfo,
    pub capture: Option<Capture>,
}

/// `ShellResult.output` shape.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Output {
    pub output: String,
    pub truncated: bool,
    pub exit: Option<i64>,
    pub signal: Option<String>,
    pub timeout: Option<bool>,
    pub killed: Option<String>,
}

pub fn output(result: &ShellResult) -> Output {
    Output {
        output: result
            .capture
            .as_ref()
            .map(|c| c.output.clone())
            .unwrap_or_else(|| MISSING.into()),
        truncated: result.capture.as_ref().is_some_and(|c| c.truncated),
        exit: result.info.exit,
        signal: result.info.signal.clone(),
        timeout: (result.info.status == ShellStatus::Timeout).then_some(true),
        killed: result.capture.as_ref().and_then(|c| c.killed.clone()),
    }
}

/// What the model gets for a command stopped because the user interrupted its call (`ShellResult.interrupted`,
/// 2.3.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupted {
    /// The output so far, as a finished call would show it.
    pub output: String,
    /// Where the full output is and the shell ID, even when the output fits (which `output` leaves unsaid).
    pub notice: String,
    /// `output` and `notice` joined: the call's failure text.
    pub message: String,
}

pub fn interrupted(result: &ShellResult) -> Interrupted {
    let stopping = if result.info.status == ShellStatus::Running {
        "; it is still being stopped"
    } else {
        ""
    };
    let stopped = format!(
        "Command interrupted by the user (shell ID: {}){stopping}.",
        result.info.id
    );
    let (output, notice) = match &result.capture {
        None => (MISSING.to_string(), stopped),
        Some(capture) if capture.truncated => (capture.output.clone(), stopped),
        Some(capture) if capture.output.is_empty() => (
            String::new(),
            format!(
                "[no output; output file: {}]\n\n{stopped}",
                result.info.file
            ),
        ),
        Some(capture) => (
            capture
                .output
                .strip_suffix('\n')
                .unwrap_or(&capture.output)
                .to_string(),
            format!("[full output saved to {}]\n\n{stopped}", result.info.file),
        ),
    };
    let message = if output.is_empty() {
        notice.clone()
    } else {
        format!("{output}\n\n{notice}")
    };
    Interrupted {
        output,
        notice,
        message,
    }
}

/// `ShellResult.notice(output, timeout)`: how the command ended, for the model. `timeout` is the limit in ms that
/// applied (none or 0 leaves out how long it waited).
pub fn notice(output: &Output, timeout: Option<u64>) -> Option<String> {
    if let Some(killed) = &output.killed {
        return Some(killed.clone());
    }
    if output.timeout == Some(true) {
        let waited = match timeout.filter(|t| *t > 0) {
            Some(t) => format!(
                " after {} seconds",
                crate::util::js::number(t as f64 / 1_000.0)
            ),
            None => String::new(),
        };
        return Some(format!(
            "Command timed out{waited}. If it needs longer and isn't waiting for input, rerun with a larger timeout.\nExit code: {}",
            exit_code(output)
        ));
    }
    if output.signal.is_some() || output.exit.is_some_and(|code| code != 0) {
        return Some(format!("Exit code: {}", exit_code(output)));
    }
    None
}

/// A signal reads as the shell's 128 + signal number convention, followed by its name (`exitCode`).
fn exit_code(output: &Output) -> String {
    if let Some(exit) = output.exit {
        return exit.to_string();
    }
    match output.signal.as_deref().and_then(signal_number) {
        Some(number) => format!(
            "{} ({})",
            128 + number,
            output.signal.as_deref().unwrap_or_default()
        ),
        None => "unknown".into(),
    }
}

/// `os.constants.signals` of the platform, in the order libuv names a signal number (its first name wins).
fn signals() -> &'static [(&'static str, i32)] {
    #[cfg(unix)]
    {
        &[
            ("SIGHUP", libc::SIGHUP),
            ("SIGINT", libc::SIGINT),
            ("SIGQUIT", libc::SIGQUIT),
            ("SIGILL", libc::SIGILL),
            ("SIGTRAP", libc::SIGTRAP),
            ("SIGABRT", libc::SIGABRT),
            ("SIGIOT", libc::SIGIOT),
            ("SIGBUS", libc::SIGBUS),
            ("SIGFPE", libc::SIGFPE),
            ("SIGKILL", libc::SIGKILL),
            ("SIGUSR1", libc::SIGUSR1),
            ("SIGSEGV", libc::SIGSEGV),
            ("SIGUSR2", libc::SIGUSR2),
            ("SIGPIPE", libc::SIGPIPE),
            ("SIGALRM", libc::SIGALRM),
            ("SIGTERM", libc::SIGTERM),
            ("SIGCHLD", libc::SIGCHLD),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ("SIGSTKFLT", libc::SIGSTKFLT),
            ("SIGCONT", libc::SIGCONT),
            ("SIGSTOP", libc::SIGSTOP),
            ("SIGTSTP", libc::SIGTSTP),
            ("SIGTTIN", libc::SIGTTIN),
            ("SIGTTOU", libc::SIGTTOU),
            ("SIGURG", libc::SIGURG),
            ("SIGXCPU", libc::SIGXCPU),
            ("SIGXFSZ", libc::SIGXFSZ),
            ("SIGVTALRM", libc::SIGVTALRM),
            ("SIGPROF", libc::SIGPROF),
            ("SIGWINCH", libc::SIGWINCH),
            ("SIGIO", libc::SIGIO),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ("SIGPOLL", libc::SIGPOLL),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ("SIGPWR", libc::SIGPWR),
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
            ("SIGINFO", libc::SIGINFO),
            ("SIGSYS", libc::SIGSYS),
        ]
    }
    #[cfg(not(unix))]
    {
        &[
            ("SIGHUP", 1),
            ("SIGINT", 2),
            ("SIGILL", 4),
            ("SIGABRT", 22),
            ("SIGFPE", 8),
            ("SIGKILL", 9),
            ("SIGSEGV", 11),
            ("SIGTERM", 15),
            ("SIGBREAK", 21),
            ("SIGWINCH", 28),
        ]
    }
}

/// `os.constants.signals[name]`.
pub fn signal_number(name: &str) -> Option<i32> {
    signals()
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, number)| *number)
}

/// The name a process killed by signal `number` reports (libuv's `signo_string`), or `SIG<number>`.
pub fn signal_name(number: i32) -> String {
    signals()
        .iter()
        .find(|(_, n)| *n == number)
        .map(|(name, _)| name.to_string())
        .unwrap_or_else(|| format!("SIG{number}"))
}

pub fn metadata(output: &Output) -> Metadata {
    let mut map = Metadata::new();
    map.insert("truncated".into(), json!(output.truncated));
    if let Some(exit) = output.exit {
        map.insert("exit".into(), json!(exit));
    }
    if let Some(signal) = &output.signal {
        map.insert("signal".into(), json!(signal));
    }
    if let Some(timeout) = output.timeout {
        map.insert("timeout".into(), json!(timeout));
    }
    if output.killed.is_some() {
        map.insert("killed".into(), json!(true));
    }
    map
}

pub struct Notification {
    pub text: String,
    pub metadata: Metadata,
}

/// `ShellResult.notification`.
pub fn notification(
    shell_id: &str,
    job_id: Option<&str>,
    command: &str,
    state: &str,
    text: &str,
    output: Option<&Output>,
) -> Notification {
    let mut meta = Metadata::new();
    meta.insert("source".into(), json!("shell"));
    meta.insert("shellID".into(), json!(shell_id));
    if let Some(job) = job_id {
        meta.insert("jobID".into(), json!(job));
    }
    meta.insert("state".into(), json!(state));
    if let Some(output) = output {
        for (k, v) in metadata(output) {
            meta.insert(k, v);
        }
    }
    Notification {
        text: crate::background_result::render(
            &format!(
                "kind=\"shell\" id=\"{}\" state=\"{state}\" command=\"{command}\"",
                job_id.unwrap_or(shell_id)
            ),
            text,
        ),
        metadata: meta,
    }
}

/// `ShellResult.userNotification` (shell commands run by the user).
pub fn user_notification(result: &ShellResult) -> Notification {
    let captured = output(result);
    let killed = result.info.status == ShellStatus::Killed;
    let status = if killed {
        Some("Cancelled".to_string())
    } else if captured.exit == Some(0) {
        None
    } else {
        Some(notice(&captured, None).unwrap_or_else(|| "Exit code: unknown".into()))
    };
    let text = [
        Some(if captured.output.is_empty() {
            no_output(captured.exit)
        } else {
            captured.output.clone()
        }),
        status,
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    let message = notification(
        &result.info.id,
        None,
        &result.info.command,
        if killed { "cancelled" } else { "completed" },
        &text,
        Some(&captured),
    );
    Notification {
        text: format!(
            "The following shell command was executed by the user:\n{}",
            message.text
        ),
        metadata: message.metadata,
    }
}

/// What a command's output file looked like when its capture was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// Bytes written.
    pub size: u64,
    /// Newlines written.
    pub newlines: u64,
    /// Byte offsets where the last two lines start (`lineStarts`), so a notice can size a cut-off line.
    pub line_starts: [u64; 2],
}

/// What is known of a daemon command's output file: its newlines and last line starts can be unknown (a file too
/// large to count, a line starting further back than the scan), and the daemon can have stopped writing it early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tail {
    pub size: u64,
    pub newlines: Option<u64>,
    pub line_starts: [Option<u64>; 2],
    /// `outputError`: why the file stopped early.
    pub stopped_early: Option<String>,
}

/// `LINE_START_SCAN_LIMIT`: how far back a line start is looked for.
pub const LINE_START_SCAN_LIMIT: u64 = 1024 * 1024;

/// The first byte of the bounded tail: the last `max_bytes` of the file.
pub fn capture_start(size: u64, max_bytes: usize) -> u64 {
    size.saturating_sub(max_bytes as u64)
}

/// Moves past UTF-8 continuation bytes (at most 3) so a byte cut never splits a character (`charBoundary`).
fn char_boundary(bytes: &[u8], offset: usize) -> usize {
    let limit = bytes.len().min(offset + 3);
    (offset..limit)
        .find(|&index| bytes[index] & 0xc0 != 0x80)
        .unwrap_or(limit)
}

/// `formatSize`: whole KB, or MB with one decimal (JS `toFixed(1)`, which rounds ties up).
fn format_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb > 1024.0 {
        let mb = kb / 1024.0;
        // Rust rounds an exact tie (x.x5, only exact for quarters) to even, toFixed upwards; other values round alike.
        let tie = (mb * 4.0).fract() == 0.0 && (mb * 2.0).fract() != 0.0;
        if tie {
            format!("{:.1} MB", (mb * 10.0).ceil() / 10.0)
        } else {
            format!("{mb:.1} MB")
        }
    } else {
        format!("{} KB", (kb + 0.5).floor())
    }
}

/// Bounded tail of an output file (the `Shell.result` capture). `window` holds the file's bytes from one byte before
/// [`capture_start`] (or from 0) to its end; that byte tells whether the tail starts on a line boundary. A tail that
/// starts mid-line drops that partial line so the line numbers stay exact, or names how much of it is shown when it is
/// the only line.
pub fn capture_tail(
    window: &[u8],
    written: Written,
    max_lines: usize,
    max_bytes: usize,
    file: &str,
) -> Capture {
    let tail = Tail {
        size: written.size,
        newlines: Some(written.newlines),
        line_starts: written.line_starts.map(Some),
        stopped_early: None,
    };
    capture_tail_of(window, &tail, max_lines, max_bytes, file)
}

/// [`capture_tail`] over what is known of a daemon command's file.
pub fn capture_tail_of(
    window: &[u8],
    tail: &Tail,
    max_lines: usize,
    max_bytes: usize,
    file: &str,
) -> Capture {
    let start = capture_start(tail.size, max_bytes);
    let before = start.saturating_sub(1);
    let page = String::from_utf8_lossy(
        &window[char_boundary(window, (start - before) as usize).min(window.len())..],
    )
    .into_owned();
    let partial = start > 0 && window.first() != Some(&b'\n');
    let ends_with_newline = page.ends_with('\n');
    let mut lines: Vec<&str> = page.split('\n').collect();
    if ends_with_newline {
        lines.pop();
    }
    let total = tail
        .newlines
        .map(|newlines| newlines + u64::from(!ends_with_newline));
    let suffix = format!("full output saved to {file}]");
    // After a write error the daemon kept running the command, but its file stopped early.
    let stopped_early = match &tail.stopped_early {
        Some(error) => format!("\n\n[output file {file} stopped early: {error}]"),
        None => String::new(),
    };
    if partial && lines.len() == 1 {
        let line_start = if ends_with_newline {
            tail.line_starts[0]
        } else {
            tail.line_starts[1]
        };
        let end = tail.size - u64::from(ends_with_newline);
        let line_size = match line_start {
            Some(line_start) => format_size(end - line_start),
            None => format!("over {}", format_size(end.min(LINE_START_SCAN_LIMIT))),
        };
        let shown = lines[0].len() as u64;
        let line = match total {
            Some(total) => format!("line {total}"),
            None => "the last line".to_string(),
        };
        return Capture {
            output: format!(
                "{}\n\n[showing the last {} of {line} ({line_size}); {suffix}{stopped_early}",
                lines[0],
                format_size(shown)
            ),
            truncated: true,
            killed: None,
        };
    }
    if start > 0 || lines.len() > max_lines {
        // JS `lines.slice(-count)`: a count of 0 keeps every line.
        let count = (max_lines as i64).min(lines.len() as i64 - i64::from(partial));
        let kept: &[&str] = match count {
            0 => &lines[..],
            n if n > 0 => &lines[lines.len() - n as usize..],
            n => &lines[(n.unsigned_abs() as usize).min(lines.len())..],
        };
        let output = match total {
            Some(total) => format!(
                "{}\n\n[showing lines {}-{total} of {total}; {suffix}{stopped_early}",
                kept.join("\n"),
                total + 1 - kept.len() as u64
            ),
            None => format!(
                "{}\n\n[showing the last {} lines; {suffix}{stopped_early}",
                kept.join("\n"),
                kept.len()
            ),
        };
        return Capture {
            output,
            truncated: true,
            killed: None,
        };
    }
    // One blank line before the notice, whether or not the output ended with a newline.
    let shown = if !stopped_early.is_empty() {
        page.strip_suffix('\n').unwrap_or(&page)
    } else {
        &page
    };
    Capture {
        output: format!("{shown}{stopped_early}"),
        truncated: false,
        killed: None,
    }
}

pub fn value(output: &Output) -> Value {
    let mut v = json!({"output": output.output, "truncated": output.truncated});
    if let Some(exit) = output.exit {
        v["exit"] = json!(exit);
    }
    if let Some(signal) = &output.signal {
        v["signal"] = json!(signal);
    }
    if let Some(timeout) = output.timeout {
        v["timeout"] = json!(timeout);
    }
    v
}

#[cfg(test)]
mod tests;
