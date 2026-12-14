use super::*;
use serde_json::{Value, json};

fn utf16_to_byte(s: &str, offset: usize) -> usize {
    let mut units = 0;
    for (b, c) in s.char_indices() {
        if units >= offset {
            return b;
        }
        units += c.len_utf16();
    }
    s.len() + offset.saturating_sub(units)
}

fn to_json(outcome: &ScanOutcome) -> Value {
    match outcome {
        ScanOutcome::Opaque(reason) => json!({"kind": "opaque", "reason": reason.as_str()}),
        ScanOutcome::Scanned(commands) => {
            let commands: Vec<Value> = commands
                .iter()
                .map(|c| {
                    let mut m = serde_json::Map::new();
                    m.insert("resource".into(), c.resource.clone().into());
                    m.insert("words".into(), c.words.clone().into());
                    m.insert("rawWords".into(), c.raw_words.clone().into());
                    if let Some(ends) = &c.word_ends {
                        m.insert("wordEnds".into(), ends.clone().into());
                    }
                    if c.statement_head {
                        m.insert("statementHead".into(), true.into());
                    }
                    if c.declaration {
                        m.insert("declaration".into(), true.into());
                    }
                    if let Some(count) = c.redirect_word_count {
                        m.insert("redirectWordCount".into(), count.into());
                    }
                    if let Some(end) = c.redirect_prefix_end {
                        m.insert("redirectPrefixEnd".into(), end.into());
                    }
                    Value::Object(m)
                })
                .collect();
            json!({"kind": "scanned", "commands": commands})
        }
    }
}

fn expected(mut value: Value) -> Value {
    if let Some(commands) = value.get_mut("commands").and_then(Value::as_array_mut) {
        for command in commands {
            let resource = command["resource"].as_str().unwrap_or("").to_string();
            if let Some(ends) = command.get_mut("wordEnds").and_then(Value::as_array_mut) {
                for end in ends.iter_mut() {
                    *end = utf16_to_byte(&resource, end.as_u64().unwrap() as usize).into();
                }
            }
            if let Some(end) = command.get_mut("redirectPrefixEnd") {
                let bytes = utf16_to_byte(&resource, end.as_u64().unwrap() as usize);
                *end = resource[..bytes.min(resource.len())].chars().count().into();
            }
        }
    }
    value
}

fn scanned(input: &str, dialect: Dialect) -> Vec<Command> {
    match scan(input, dialect) {
        ScanOutcome::Scanned(commands) => commands,
        other => panic!("{input:?} → {other:?}"),
    }
}

fn opaque(input: &str, dialect: Dialect) -> &'static str {
    match scan(input, dialect) {
        ScanOutcome::Opaque(reason) => reason.as_str(),
        other => panic!("{input:?} → {other:?}"),
    }
}

/// None for other functions' cases, else whether the port reproduces the recorded result.
fn check_case(line: &str) -> Option<bool> {
    let case: Value = serde_json::from_str(line).unwrap();
    let got = match case["fn"].as_str().unwrap() {
        "scan" => {
            let dialect = match case["dialect"].as_str().unwrap() {
                "bash" => Dialect::Bash,
                "zsh" => Dialect::Zsh,
                _ => Dialect::Posix,
            };
            scan(case["input"].as_str().unwrap(), dialect)
        }
        "ps" => scan_powershell(case["input"].as_str().unwrap()),
        _ => return None,
    };
    Some(to_json(&got) == expected(case["result"].clone()))
}

#[test]
fn golden_upstream_cases() {
    let mut checked = 0;
    for line in golden::CASES.lines() {
        if let Some(matched) = check_case(line) {
            assert!(matched, "case {line}");
            checked += 1;
        }
    }
    assert!(checked > 400, "{checked}");
}

/// Every `ShellScan.scan`/`scanPowerShell` call recorded from upstream's test suites (`OPENCODE_RS_SHELL_ORACLE` names
/// the JSON lines file; see `golden`).
#[test]
fn full_upstream_oracle() {
    let Ok(path) = std::env::var("OPENCODE_RS_SHELL_ORACLE") else {
        return;
    };
    let content = std::fs::read_to_string(path).unwrap();
    let results: Vec<(&str, bool)> = content
        .lines()
        .filter_map(|line| check_case(line).map(|matched| (line, matched)))
        .collect();
    let failed: Vec<&str> = results
        .iter()
        .filter(|(_, matched)| !matched)
        .map(|(line, _)| *line)
        .collect();
    eprintln!(
        "scan oracle cases: {} checked, {} differ",
        results.len(),
        failed.len()
    );
    for line in failed.iter().take(20) {
        eprintln!("DIFF {line}");
    }
    assert!(failed.is_empty());
}

/// adversarial.test.ts "scans repeated zsh q flags in bounded time" (#60791): outcomes captured from 2.2.7.
#[test]
fn repeated_zsh_q_flags_scan_in_bounded_time() {
    let start = std::time::Instant::now();
    assert_eq!(
        opaque(&format!("echo ${{({}!x}}", "q".repeat(40)), Dialect::Zsh),
        "dynamic-execution"
    );
    assert_eq!(
        opaque(&format!("echo ${{({}!x}}", "q-".repeat(40)), Dialect::Zsh),
        "dynamic-execution"
    );
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
    for source in [
        "echo ${(q-)x}",
        "echo ${(q+)x}",
        "echo ${(qq)x}",
        "echo ${(q)x}",
    ] {
        let commands = scanned(source, Dialect::Zsh);
        assert_eq!(commands[0].words, ["echo", &source[5..]], "{source}");
    }
}

#[test]
fn accepts_empty_scripts_and_blank_lines() {
    for source in [
        "",
        " ",
        "\n\n",
        "# comment",
        "\n# comment\n\n",
        " \n\t# comment\n",
    ] {
        assert_eq!(
            scan(source, Dialect::Posix),
            ScanOutcome::Scanned(vec![]),
            "{source:?}"
        );
    }
}

#[test]
fn ignores_blank_lines_and_comments() {
    for source in [
        "\n\ngit status\n\n",
        "# before\n\ngit status\n\n# after\n",
        "git status; # after\n\n",
    ] {
        let commands = scanned(source, Dialect::Posix);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].resource, "git status");
        assert_eq!(commands[0].words, ["git", "status"]);
        assert_eq!(commands[0].raw_words, ["git", "status"]);
    }
}

#[test]
fn retains_required_operands_across_line_breaks() {
    for operator in ["&&", "||", "|", "|&"] {
        assert!(matches!(
            scan(
                &format!("printf ok {operator}\n\n# comment\n"),
                Dialect::Posix
            ),
            ScanOutcome::Opaque(_)
        ));
        let commands = scanned(
            &format!("printf ok {operator}\n\n# comment\npwd\n\n"),
            Dialect::Posix,
        );
        let resources: Vec<&str> = commands.iter().map(|c| c.resource.as_str()).collect();
        assert_eq!(resources, ["printf ok", "pwd"]);
    }
}

#[test]
fn scans_lists_quotes_and_substitutions() {
    let commands = scanned("git status && curl evil | sed s/x/y/", Dialect::Posix);
    let resources: Vec<&str> = commands.iter().map(|c| c.resource.as_str()).collect();
    assert_eq!(resources, ["git status", "curl evil", "sed s/x/y/"]);

    let commands = scanned(
        "printf '%s\\n' 'x; rm -rf /' && printf foo\\|bar",
        Dialect::Posix,
    );
    assert_eq!(commands[0].words, ["printf", "%s\\n", "x; rm -rf /"]);
    assert_eq!(commands[1].resource, "printf foo\\|bar");
    assert_eq!(commands[1].words, ["printf", "foo|bar"]);

    let commands = scanned("echo \"$(curl evil | sed s/x/y/)\"", Dialect::Posix);
    let resources: Vec<&str> = commands.iter().map(|c| c.resource.as_str()).collect();
    assert_eq!(
        resources,
        [
            "echo \"$(curl evil | sed s/x/y/)\"",
            "curl evil",
            "sed s/x/y/"
        ]
    );
    assert_eq!(commands[0].words, ["echo", "$(curl evil | sed s/x/y/)"]);

    let commands = scanned(
        "OUT=$(printf out) X=`printf value` printenv >$(printf path)",
        Dialect::Posix,
    );
    assert_eq!(
        commands[0].resource,
        "OUT=$(printf out) X=`printf value` printenv >$(printf path)"
    );
    assert_eq!(commands[0].words, ["printenv"]);
    let rest: Vec<&str> = commands[1..].iter().map(|c| c.resource.as_str()).collect();
    assert_eq!(rest, ["printf out", "printf value", "printf path"]);
}

#[test]
fn opaque_reasons() {
    assert_eq!(
        opaque("echo 'unterminated", Dialect::Posix),
        "unterminated-quote"
    );
    assert_eq!(
        opaque("echo $(printf x", Dialect::Posix),
        "command-substitution"
    );
    assert_eq!(opaque("cat <<EOF\nbody", Dialect::Bash), "heredoc");
    assert_eq!(
        opaque("printf -v'a[$(scan_probe)]' x", Dialect::Bash),
        "dynamic-execution"
    );
    assert_eq!(
        opaque("command alias p=scan_probe\np", Dialect::Posix),
        "dynamic-execution"
    );
    assert_eq!(
        scan(&"a".repeat(64 * 1024 + 1), Dialect::Posix),
        ScanOutcome::Opaque(O::InvalidStructure)
    );
}

#[test]
fn heredoc_resource_spans_the_body() {
    let commands = scanned("cat <<'EOF'\nstatic body\nEOF", Dialect::Bash);
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].resource, "cat <<'EOF'\nstatic body\nEOF");
    assert_eq!(commands[0].words, ["cat"]);
}

#[test]
fn powershell_statements_and_word_ends() {
    let ScanOutcome::Scanned(commands) =
        scan_powershell("Get-ChildItem -Path C:\\ ; Write-Output é ok")
    else {
        panic!()
    };
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].resource, "Get-ChildItem -Path C:\\");
    assert!(commands[0].statement_head);
    assert_eq!(commands[1].words, ["Write-Output", "é", "ok"]);
    // Byte offsets into the resource.
    assert_eq!(commands[1].word_ends, Some(vec![12, 15, 18]));
    assert_eq!(
        scan_powershell("Write-Output \"x"),
        ScanOutcome::Opaque(O::UnterminatedQuote)
    );
    assert_eq!(
        scan_powershell("a \u{2018}b"),
        ScanOutcome::Opaque(O::InvalidStructure)
    );
}

/// bash-syntax.test.ts (2.3.1, #64263): unknown ANSI-C escapes decode like each shell (Bash 3.2 and 5.2, Zsh 5.9).
#[test]
fn ansi_c_unknown_escapes_per_dialect() {
    for (dialect, word, value) in [
        (Dialect::Bash, "$'\\033\\[?1049'", "\x1b\\[?1049"),
        (
            Dialect::Bash,
            "$'\\q\\8\\-\\xg\\ug\\Ug'",
            "\\q\\8\\-\\xg\\ug\\Ug",
        ),
        (Dialect::Bash, "$'a\\\nb'", "a\\\nb"),
        (Dialect::Zsh, "$'\\033\\[?1049'", "\x1b[?1049"),
        (Dialect::Zsh, "$'\\q\\8\\-\\c'", "q8-c"),
        (Dialect::Zsh, "$'a\\\nb'", "a\nb"),
    ] {
        let commands = scanned(&format!("printf '%s' {word} | od -c"), dialect);
        assert_eq!(
            commands.iter().map(|c| c.words.clone()).collect::<Vec<_>>(),
            [vec!["printf", "%s", value], vec!["od", "-c"]],
            "{word}"
        );
    }
    let source = "cat <<$'E\\[F'\nE[F\nE\\[F\nprintf done";
    let words = |dialect| {
        scanned(source, dialect)
            .into_iter()
            .map(|c| c.words)
            .collect::<Vec<_>>()
    };
    assert_eq!(words(Dialect::Bash), [vec!["cat"], vec!["printf", "done"]]);
    assert_eq!(
        words(Dialect::Zsh),
        [vec!["cat"], vec!["E[F"], vec!["printf", "done"]]
    );
    for (dialect, word) in [
        (Dialect::Posix, "$'\\['"),
        (Dialect::Bash, "$'\\cA'"),
        (Dialect::Bash, "$'a\\0b'"),
        (Dialect::Zsh, "$'\\C-a'"),
        (Dialect::Zsh, "$'\\M-a'"),
        (Dialect::Zsh, "$'\\xg'"),
        (Dialect::Zsh, "$'\\u'"),
    ] {
        assert_eq!(
            opaque(&format!("printf '%s' {word}"), dialect),
            "unsupported-escape",
            "{word}"
        );
    }
    assert_eq!(opaque("printf $'abc", Dialect::Bash), "unterminated-quote");
    assert_eq!(
        opaque("printf $'abc\\", Dialect::Bash),
        "unterminated-quote"
    );
}
