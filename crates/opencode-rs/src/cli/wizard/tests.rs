use super::*;
use crate::cli::prompt::ScriptTerminal;
use crate::cli::spec;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn labels() {
    assert_eq!(humanize("max-count"), "Max count");
    assert_eq!(
        humanize("operation | method path"),
        "Operation | method path"
    );
    assert_eq!(humanize("--"), "--");
    let root = spec::root();
    let run = root.find("run").unwrap();
    let labels: Vec<String> = run
        .params
        .iter()
        .map(|p| match p {
            Param::Flag(f) => Single::Flag(f).label(),
            Param::Arg(a) => Single::Arg(a).label(),
        })
        .collect();
    assert_eq!(
        labels,
        [
            "Message",
            "Continue the last session (--continue)",
            "Session (--session)",
            "Fork (--fork)",
            "Worktree (--worktree)",
            "Model (--model)",
            "Agent to use (--agent)",
            "Output format (--format)",
            "File to attach to the message (--file)",
            "Session title (--title)",
            "Archived (--archived)",
            "Show thinking blocks (--thinking)",
            "Auto (--auto)",
            "Yolo (--yolo)",
            "Dangerously skip permissions (--dangerously-skip-permissions)",
        ]
    );
}

#[test]
fn command_lines_quote_and_wrap() {
    assert_eq!(
        format_shell_arg("a/b:c@d%e+f=g,h-i_j.k"),
        "a/b:c@d%e+f=g,h-i_j.k"
    );
    assert_eq!(format_shell_arg(""), "''");
    assert_eq!(format_shell_arg("it's here"), "'it'\"'\"'s here'");
    let line: Vec<String> = std::iter::once("opencode-rs".to_string())
        .chain((0..12).map(|i| format!("word{i:02}-xxxxxx")))
        .collect();
    let wrapped = wrap_command(&line);
    assert_eq!(wrapped.len(), 3);
    assert!(wrapped[0].starts_with("  $ opencode-rs word00-xxxxxx") && wrapped[0].ends_with(" \\"));
    assert!(js_len(&wrapped[0]) <= 90);
    assert!(wrapped[1].starts_with("    word"));
}

#[test]
fn introduction_completion_quit_without_colors() {
    assert_eq!(
        render_introduction(
            "opencode-rs",
            "2.2.2",
            Some("opencode-rs command line interface"),
            false
        ),
        "opencode-rs v2.2.2 · Command wizard\nopencode-rs command line interface\nBuild a command interactively. Press Ctrl+C to cancel.\n"
    );
    assert_eq!(
        render_completion(&s(&["opencode-rs", "models"]), false),
        "Command ready\n  $ opencode-rs models\n"
    );
    assert_eq!(render_quit(false), "\nWizard cancelled.");
    assert_eq!(render_quit(true), "\n\x1b[31mWizard cancelled.\x1b[0m");
}

#[test]
fn values_failing_the_parameter_parse_end_the_wizard() {
    let root = spec::root();
    let mut term = ScriptTerminal::new(&["y", "-", "1", "\r"], 100);
    let end = run(
        &root,
        &s(&["stats", "--wizard"]),
        &s(&["opencode-rs", "stats"]),
        "2.2.2",
        false,
        &mut term,
    );
    match end {
        End::Failed(e) => assert_eq!(
            e.message(),
            "Invalid value for flag --days: \"-1\". Expected: Schema validation failed: Expected a value greater than or equal to 0"
        ),
        other => panic!("{other:?}"),
    }
}

/// Transcripts of upstream 2.2.2's `--wizard` on a terminal (or with piped stdin and stdout), captured with
/// the same key chunks: colors, cursor and erase sequences, validation messages, cancellation, keys
/// dropped after a submission, narrow widths and wide characters. The command's own output after
/// `Run this command?` and Bun's stack trace after an error's first line are cut.
#[test]
#[cfg(feature = "upstream-fixtures")]
fn upstream_transcripts() {
    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        args: Vec<String>,
        keys: Vec<String>,
        columns: usize,
        colors: bool,
        end: serde_json::Value,
        expected: String,
    }
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../tests/golden/wizard.json")).unwrap();
    assert!(cases.len() >= 20);
    let root = spec::root();
    for case in cases {
        let crate::cli::Outcome::Wizard { path } = crate::cli::resolve(&root, &case.args) else {
            panic!("{}: not a wizard", case.name)
        };
        let mut term = ScriptTerminal::new(&case.keys, case.columns);
        let end = run(&root, &case.args, &path, "VERSION", case.colors, &mut term);
        let mut actual = term.out.clone();
        let kind = match &end {
            End::Run(_) => "run",
            End::Declined => "declined",
            End::Cancelled => "cancelled",
            End::Failed(e) => {
                actual.push_str(&crate::cli::pretty_cli(e));
                "failed"
            }
        };
        // Recorded with `defaultTheme`.
        let mut expected = crate::cli::prompt::platform_figures(&case.expected);
        if let Some(error) = case.end.get("error").and_then(|e| e.as_str()) {
            expected.push_str(error);
        }
        assert_eq!(kind, case.end["kind"], "{}", case.name);
        assert_eq!(actual, expected, "{}", case.name);
    }
}

#[test]
fn the_built_line_runs_as_typed() {
    let root = spec::root();
    let d = "\x1b[B";
    let keys = [d, d, d, d, "\r", d, d, d, "\r", "y", d, "\r", "\r"];
    let mut term = ScriptTerminal::new(&keys, 100);
    assert_eq!(
        run(
            &root,
            &s(&["--wizard"]),
            &s(&["opencode-rs"]),
            "2.2.2",
            false,
            &mut term
        ),
        End::Run(s(&["debug", "paths", "home"]))
    );
    let keys = ["y", "-x", "\r", "\r", "\r"];
    let mut term = ScriptTerminal::new(&keys, 100);
    let args = s(&["session", "import", "--wizard=true"]);
    let end = run(
        &root,
        &args,
        &s(&["opencode-rs", "session", "import"]),
        "2.2.2",
        false,
        &mut term,
    );
    assert_eq!(
        end,
        End::Run(s(&["session", "import", "--directory=-x", ""])),
        "{}",
        term.out
    );
}
