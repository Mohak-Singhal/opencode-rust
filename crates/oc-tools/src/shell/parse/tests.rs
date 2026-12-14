//! Unit tests for permission scanning of shell commands.

use super::*;
use serde_json::{Value, json};

fn run(command: &str, shell: &str) -> Result<ScanResult, String> {
    scan(command, shell, "/workspace", Path::new("/home/user")).map_err(|error| error.to_string())
}

fn cmd(resource: &str, save: &str) -> ScanCommand {
    ScanCommand {
        resource: resource.into(),
        save: save.into(),
    }
}

fn to_json(result: Result<ScanResult, OpaqueError>) -> Value {
    match result {
        Ok(result) => json!({
            "commands": result.commands.iter().map(|c| json!({"resource": c.resource, "save": c.save})).collect::<Vec<_>>(),
            "directories": result.directories,
        }),
        Err(error) => json!({"error": error.to_string()}),
    }
}

/// None for other functions' cases, else whether the port reproduces the recorded result.
fn check_parse_case(line: &str) -> Option<bool> {
    let case: Value = serde_json::from_str(line).unwrap();
    if case["fn"] != "parse" {
        return None;
    }
    let result = scan(
        case["command"].as_str().unwrap(),
        case["shell"].as_str().unwrap(),
        case["cwd"].as_str().unwrap(),
        Path::new(case["home"].as_str().unwrap_or("/home/user")),
    );
    let expected = match case.get("error") {
        Some(error) => json!({"error": error}),
        None => case["result"].clone(),
    };
    let got = to_json(result);
    if got != expected && std::env::var("OPENCODE_RS_SHELL_ORACLE_VERBOSE").is_ok() {
        eprintln!(
            "GOT {got}
FOR {line}"
        );
    }
    Some(got == expected)
}

// Recorded from upstream on Linux: on Windows `parse.ts` resolves paths with `path.win32` and leaves Bash's tilde
// prefixes (`~+`, `~-`, `~user`) alone, so these POSIX cases do not apply there.
#[cfg(unix)]
#[test]
fn golden_upstream_cases() {
    let mut checked = 0;
    for line in super::super::scan::golden::CASES.lines() {
        if let Some(matched) = check_parse_case(line) {
            assert!(matched, "case {line}");
            checked += 1;
        }
    }
    assert!(checked > 300, "{checked}");
}

/// Every `ShellParse.scan` call recorded from upstream's test suites (`OPENCODE_RS_SHELL_ORACLE` names the JSON lines
/// file; see `scan::golden`). Cases that read `/etc/passwd` must be recorded on this machine; PowerShell
/// `$env:` cases read the recording process's environment and are skipped.
#[test]
fn full_upstream_oracle() {
    let Ok(path) = std::env::var("OPENCODE_RS_SHELL_ORACLE") else {
        return;
    };
    let content = std::fs::read_to_string(path).unwrap();
    let environment = Regex::new(r"(?i)\$\{?env:").unwrap();
    let results: Vec<(&str, bool)> = content
        .lines()
        .filter(|line| !environment.is_match(line))
        .filter_map(|line| check_parse_case(line).map(|matched| (line, matched)))
        .collect();
    let failed: Vec<&str> = results
        .iter()
        .filter(|(_, matched)| !matched)
        .map(|(line, _)| *line)
        .collect();
    eprintln!(
        "parse oracle cases: {} checked, {} differ",
        results.len(),
        failed.len()
    );
    for line in failed.iter().take(20) {
        eprintln!("DIFF {line}");
    }
    assert!(failed.is_empty());
}

#[test]
fn lists_and_arity_prefixes() {
    assert_eq!(
        run("git status && npm run test -- --watch", "bash").unwrap(),
        ScanResult {
            commands: vec![
                cmd("git status", "git status *"),
                cmd("npm run test -- --watch", "npm run test *")
            ],
            directories: vec![],
        }
    );
}

#[test]
fn directories_are_separated_from_commands() {
    assert_eq!(
        run("cd 'src dir' && git status", "bash").unwrap(),
        ScanResult {
            commands: vec![cmd("git status", "git status *")],
            directories: vec!["src dir".into()],
        }
    );
    assert_eq!(
        run("cd ~/x", "/bin/bash").unwrap().directories,
        ["/home/user/x"]
    );
    assert_eq!(
        run("cd ~/", "/bin/bash").unwrap().directories,
        ["/home/user"]
    );
    // A dynamic `cd` keeps the command as a permission resource.
    let dynamic = run("cd $HOME", "bash").unwrap();
    assert!(dynamic.directories.is_empty());
    assert_eq!(dynamic.commands, vec![cmd("cd $HOME", "cd *")]);
}

#[test]
fn wrapped_and_tilde_directories() {
    let wrapped = run(
        "command cd /outside; builtin cd /elsewhere; command -v cd",
        "bash",
    )
    .unwrap();
    assert_eq!(wrapped.directories, ["/outside", "/elsewhere"]);
    assert_eq!(
        wrapped.commands,
        vec![
            cmd("command cd /outside", "command *"),
            cmd("builtin cd /elsewhere", "builtin *"),
            cmd("command -v cd", "command *"),
        ]
    );
    let tilde = run(
        "cd ~+/../outside && cd ~- && cd ~+1 && cd ~0 && cd ~__opencode_nonexistent_user__",
        "/bin/bash",
    )
    .unwrap();
    if cfg!(windows) {
        // Windows has no Bash tilde prefixes (`expandKnownDirectory`): they stay as written, as plain directories.
        assert_eq!(
            tilde.directories,
            [
                "~+/../outside",
                "~-",
                "~+1",
                "~0",
                "~__opencode_nonexistent_user__"
            ]
        );
        assert!(tilde.commands.is_empty());
    } else {
        assert_eq!(tilde.directories, ["/outside"]);
        assert_eq!(tilde.commands.len(), 4);
    }
    let globs = run(
        "cd {..,x} && cd .[.] && cd .? && cd $'\\x2e'[.] && cd '.[.]'",
        "/bin/bash",
    )
    .unwrap();
    assert_eq!(globs.directories, [".[.]"]);
    assert_eq!(globs.commands.len(), 4);
}

#[test]
fn heredoc_resource_is_the_whole_text() {
    let command = "cat <<'EOF'\nstatic body\nEOF";
    assert_eq!(
        run(command, "bash").unwrap().commands,
        vec![cmd(command, "cat *")]
    );
}

#[test]
fn declarations_produce_only_nested_commands() {
    assert_eq!(
        run("export A=$(git rev-parse HEAD)", "bash")
            .unwrap()
            .commands,
        vec![cmd("git rev-parse HEAD", "git rev-parse *")]
    );
}

#[test]
fn redirects_and_method_calls_are_resources() {
    assert_eq!(
        run(">> ~/.zshrc <<< 'x'; export -p > ~/.bashrc", "/bin/zsh")
            .unwrap()
            .commands,
        vec![
            cmd(">> ~/.zshrc <<< 'x'", ">> *"),
            cmd("export -p > ~/.bashrc", "export *"),
        ]
    );
    assert_eq!(
        run(
            "[IO.File]::Delete(\"C:\\victim\"); $proc.Kill(); \"x\" >> ~/.bashrc",
            "pwsh"
        )
        .unwrap()
        .commands,
        vec![
            cmd("[IO.File]::Delete(\"C:\\victim\")", "[IO.File]::Delete(*"),
            cmd("$proc.Kill()", "$proc.Kill(*"),
            cmd("\"x\" >> ~/.bashrc", "\"x\" *"),
        ]
    );
}

#[test]
fn opaque_is_an_error() {
    assert_eq!(
        run("cat <<EOF\nbody", "bash").unwrap_err(),
        "Portable shell scanner cannot analyze command: heredoc"
    );
}

#[test]
fn powershell_directories_and_case() {
    let result = run("Set-Location -Path $HOME/src; Get-ChildItem", "pwsh").unwrap();
    assert_eq!(result.directories, ["/home/user/src"]);
    assert_eq!(
        result.commands,
        vec![cmd("Get-ChildItem", "Get-ChildItem *")]
    );
    let literal = run(
        "Set-Location -LiteralPath '..\\outside'; Get-ChildItem",
        "pwsh",
    )
    .unwrap();
    assert_eq!(literal.directories, ["..\\outside"]);
    let stack = run("Push-Location -StackName s /outside", "pwsh").unwrap();
    assert!(stack.directories.is_empty());
    assert_eq!(
        stack.commands,
        vec![cmd(
            "Push-Location -StackName s /outside",
            "Push-Location *"
        )]
    );
}

#[test]
fn prefix_uses_longest_known_arity() {
    let tokens = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
    assert_eq!(
        prefix(&tokens("git config user.name x")),
        tokens("git config user.name")
    );
    assert_eq!(
        prefix(&tokens("docker compose up -d")),
        tokens("docker compose up")
    );
    assert_eq!(prefix(&tokens("cat a b")), tokens("cat"));
    assert_eq!(prefix(&tokens("unknown a b")), tokens("unknown"));
    assert_eq!(prefix(&tokens("aws s3")), tokens("aws s3"));
    assert!(prefix(&[]).is_empty());
}

#[test]
fn shell_names() {
    assert_eq!(shell_name("/usr/bin/Bash"), "bash");
    assert!(is_powershell("/opt/microsoft/powershell/7/pwsh"));
    assert!(!is_powershell("/bin/zsh"));
}
