//! Static completion assets: every `machine update` flag from the CLI help is offered by all four shells, the
//! subcommand appears once, root/prompt `-p` is offered, and each script parses in its own shell when available.

use std::process::Command;

fn completions(shell: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_opencode-rs"))
        .args(["--completions", shell])
        .output()
        .expect("run opencode-rs --completions");
    assert!(
        output.status.success(),
        "{shell} completions failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn machine_update_flags_match_help_in_all_four_shells() {
    let help = Command::new(env!("CARGO_BIN_EXE_opencode-rs"))
        .args(["machine", "update", "--help"])
        .output()
        .expect("run opencode-rs machine update --help");
    let help = String::from_utf8(help.stdout).unwrap();
    for flag in ["--all", "--to", "--force", "--wait"] {
        assert!(help.contains(flag), "help is missing {flag}: {help}");
    }
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let script = completions(shell);
        for flag in ["--all", "--to", "--force", "--wait"] {
            assert!(script.contains(flag), "{shell} is missing {flag}");
        }
        if shell != "bash" {
            assert!(
                script.contains("Update a machine") && script.contains("worker"),
                "{shell} is missing the machine update description"
            );
        }
        assert!(script.contains("--prompt"), "{shell} lost --prompt");
        assert!(
            script.lines().any(|line| line.contains("-p")),
            "{shell} is missing the -p alias"
        );
    }
}

#[test]
fn machine_update_is_defined_once_in_each_shell() {
    let cases = [
        ("bash", "_opencode_rs_machine_update()"),
        ("zsh", "_opencode_rs_machine_update()"),
        (
            "powershell",
            "$global:_opencode_rs_Completions['machine update']",
        ),
    ];
    for (shell, needle) in cases {
        let script = completions(shell);
        assert_eq!(
            script.matches(needle).count(),
            1,
            "{shell} should define {needle} exactly once"
        );
    }
    let fish = completions("fish");
    assert_eq!(
        fish.matches("-a 'update' -d 'Update a machine'").count(),
        1,
        "fish should offer update exactly once"
    );
}

#[test]
fn completion_scripts_parse_in_their_shells() {
    for (shell, flag) in [("bash", "-n"), ("zsh", "-n"), ("fish", "-n")] {
        let mut shell_command = std::ffi::OsString::from(shell);
        let mut cygpath_command = None;
        if cfg!(windows)
            && shell == "bash"
            && let Ok(output) = Command::new("where.exe").arg("bash.exe").output()
            && output.status.success()
            && let Some(git_bash) = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(std::path::PathBuf::from)
                .find(|path| {
                    path.components()
                        .any(|part| part.as_os_str().eq_ignore_ascii_case("Git"))
                })
        {
            let root = git_bash.parent().and_then(std::path::Path::parent).unwrap();
            shell_command = git_bash.clone().into_os_string();
            cygpath_command = Some(root.join("usr").join("bin").join("cygpath.exe"));
        }
        let version = Command::new(&shell_command).arg("--version").output();
        if !version.is_ok_and(|output| output.status.success()) {
            eprintln!("{shell} is not installed; syntax check skipped");
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(format!("opencode-rs.{shell}"));
        std::fs::write(&file, completions(shell)).unwrap();
        let file_arg = if let Some(cygpath) = cygpath_command {
            let output = Command::new(cygpath)
                .args(["-u", file.to_str().unwrap()])
                .output()
                .expect("convert completion path for Git Bash");
            assert!(
                output.status.success(),
                "cygpath could not convert completion path: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        } else {
            file.to_str().unwrap().to_owned()
        };
        let output = Command::new(&shell_command)
            .args([flag, &file_arg])
            .output()
            .expect("run shell syntax check");
        assert!(
            output.status.success(),
            "{shell} rejected its completion script: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    if Command::new("pwsh").arg("-v").output().is_ok() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("opencode-rs.ps1");
        std::fs::write(&file, completions("powershell")).unwrap();
        let output = Command::new("pwsh")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "[scriptblock]::Create((Get-Content -Raw '{}')) | Out-Null",
                    file.display()
                ),
            ])
            .output()
            .expect("run pwsh syntax check");
        assert!(
            output.status.success(),
            "PowerShell rejected its completion script: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    } else {
        eprintln!("pwsh is not installed; PowerShell syntax check skipped");
    }
}
