//! Unit tests for `ripgrep`.

use super::*;

#[test]
fn args_exact() {
    assert_eq!(
        glob_args("**/*.ts", false, false),
        vec![
            "--no-config",
            "--files",
            "--glob=**/*.ts",
            "--glob=!**/.*",
            "--glob=!**/.git/**",
            "."
        ]
    );
    assert_eq!(
        glob_args("*", true, true),
        vec![
            "--no-config",
            "--files",
            "--hidden",
            "--follow",
            "--glob=*",
            "--glob=!**/.git/**",
            "."
        ]
    );
    let input = GrepInput {
        cwd: Path::new("."),
        pattern: "foo",
        file: Some("a.ts"),
        include: Some("*.ts"),
        literal: true,
        case_sensitive: Some(false),
        limit: 1,
    };
    assert_eq!(
        grep_args(&input),
        vec![
            "--no-config",
            "--json",
            "--hidden",
            "--no-messages",
            "--fixed-strings",
            "--ignore-case",
            "--glob=*.ts",
            "--glob=!**/.git/**",
            "--",
            "foo",
            "a.ts"
        ]
    );
    assert_eq!(
        find_args("*", &["node_modules".into()], false, false),
        vec![
            "--no-config",
            "--files",
            "--glob=!node_modules",
            "--glob=!**/.git/**",
            "."
        ]
    );
}

#[test]
fn paths_and_json() {
    assert_eq!(normalize_path("././a/b"), "a/b");
    assert_eq!(normalize_path(".\\a\\b"), "a/b");
    assert_eq!(normalize_path("//x"), "x");
    let line = r#"{"type":"match","data":{"path":{"text":"./src/a.ts"},"lines":{"text":"let x = 1\n"},"line_number":3,"absolute_offset":10,"submatches":[{"match":{"text":"x"},"start":4,"end":5}]}}"#;
    let m = parse_grep_line(line).unwrap().unwrap();
    assert_eq!(m.path, "src/a.ts");
    assert_eq!(m.text, "let x = 1\n");
    assert_eq!(m.line, 3);
    assert_eq!(
        m.submatches[0],
        Submatch {
            text: "x".into(),
            start: 4,
            end: 5
        }
    );
    assert!(
        parse_grep_line(r#"{"type":"begin","data":{}}"#)
            .unwrap()
            .is_none()
    );
    assert!(parse_grep_line("nope").is_err());
}

/// ripgrep.test.ts "ends oversized line previews on a whole character" (2.3.1, #63967).
#[test]
fn truncates_long_lines_on_a_whole_character() {
    let long = "a".repeat(2_500);
    assert_eq!(truncate_line(&long), format!("{}...", "a".repeat(2_000)));
    for (count, shown) in [
        (1_998, format!("{}😀...", "x".repeat(1_998))),
        (1_999, format!("{}...", "x".repeat(1_999))),
        (2_000, format!("{}...", "x".repeat(2_000))),
    ] {
        assert_eq!(
            truncate_line(&format!("{}😀tail\n", "x".repeat(count))),
            shown
        );
    }
}

/// ripgrep.test.ts "greps lines that are not valid UTF-8" (2.3.1, #62249): rg's base64 `bytes` decode lossily.
#[test]
fn keeps_matches_that_are_not_valid_utf8() {
    use base64::Engine;
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let line = format!(
        r#"{{"type":"match","data":{{"path":{{"bytes":"{}"}},"lines":{{"bytes":"{}"}},"line_number":1,"absolute_offset":0,"submatches":[{{"match":{{"text":"needle"}},"start":0,"end":6}},{{"match":{{"bytes":"{}"}},"start":7,"end":11}}]}}}}"#,
        b64(b"./lat\xe9.txt"),
        b64(b"needle caf\xe9\n"),
        b64(b"caf\xe9")
    );
    let m = parse_grep_line(&line).unwrap().unwrap();
    assert_eq!(
        (m.path.as_str(), m.text.as_str()),
        ("lat\u{FFFD}.txt", "needle caf\u{FFFD}\n")
    );
    assert_eq!(
        m.submatches
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>(),
        ["needle", "caf\u{FFFD}"]
    );
}

#[test]
fn recognizes_invalid_glob_reports() {
    assert_eq!(
        invalid_glob("rg: error parsing glob '[': unclosed character class; missing ']'\n")
            .as_deref(),
        Some("'[': unclosed character class; missing ']'")
    );
    assert_eq!(
        invalid_glob("error parsing glob '[': x").as_deref(),
        Some("'[': x")
    );
    assert_eq!(
        invalid_glob("./.ignore: line 1: error parsing glob '[z-a]': invalid range; 'z' > 'a'"),
        None
    );
}

// ripgrep.test.ts "RipgrepBinary.verify"
#[test]
fn verifies_downloads_against_the_pinned_hash() {
    use sha2::Digest;
    let bytes = b"ripgrep archive";
    let hash: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(verify(bytes, "ripgrep.tar.gz", &hash).is_ok());
    let error = verify(bytes, "ripgrep.tar.gz", &"0".repeat(64)).unwrap_err();
    assert!(error.starts_with("ripgrep download ripgrep.tar.gz failed SHA-256 verification"));
    assert_eq!(
        error,
        format!(
            "ripgrep download ripgrep.tar.gz failed SHA-256 verification: expected {}, got {hash}",
            "0".repeat(64)
        )
    );
}

#[tokio::test]
async fn runs_system_ripgrep_when_available() {
    let Some(rg) = crate::util::which("rg", None) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello\nworld\n").unwrap();
    std::fs::write(dir.path().join(".hidden"), "hello\n").unwrap();
    let mut ripgrep = Ripgrep::new(dir.path().join("bin"), reqwest::Client::new());
    ripgrep.override_path = Some(rg);
    let files = ripgrep
        .glob(GlobInput {
            cwd: dir.path(),
            pattern: "*",
            limit: 10,
            hidden: false,
            follow: false,
        })
        .await
        .unwrap();
    assert_eq!(files, vec!["a.txt"]);
    let matches = ripgrep
        .grep(GrepInput {
            cwd: dir.path(),
            pattern: "hello",
            file: None,
            include: None,
            literal: false,
            case_sensitive: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(matches.len(), 2);
    let err = ripgrep
        .grep(GrepInput {
            cwd: dir.path(),
            pattern: "(",
            file: None,
            include: None,
            literal: false,
            case_sensitive: None,
            limit: 10,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, RipgrepError::InvalidPattern(m) if m.contains("regex parse error")));
    let none = ripgrep
        .grep(GrepInput {
            cwd: dir.path(),
            pattern: "zzz",
            file: None,
            include: None,
            literal: false,
            case_sensitive: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(none.is_empty());
    let one = ripgrep
        .grep(GrepInput {
            cwd: dir.path(),
            pattern: "hello",
            file: None,
            include: None,
            literal: false,
            case_sensitive: None,
            limit: 1,
        })
        .await
        .unwrap();
    assert_eq!(one.len(), 1);
    // ripgrep.test.ts / tool-search.test.ts (2.3.1, #63960): a malformed filename glob is its own error.
    let glob = ripgrep
        .glob(GlobInput {
            cwd: dir.path(),
            pattern: "[",
            limit: 10,
            hidden: false,
            follow: false,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&glob, RipgrepError::InvalidGlob(m) if m.starts_with("'[': ")),
        "{glob:?}"
    );
    let include = ripgrep
        .grep(GrepInput {
            cwd: dir.path(),
            pattern: "hello",
            file: None,
            include: Some("["),
            literal: false,
            case_sensitive: None,
            limit: 10,
        })
        .await
        .unwrap_err();
    assert_eq!(include, glob);
    // A malformed ignore file and a broken symlink still leave the matching files.
    #[cfg(unix)]
    {
        let tree = tempfile::tempdir().unwrap();
        std::fs::write(tree.path().join("visible.ts"), "needle\n").unwrap();
        std::fs::write(tree.path().join(".ignore"), "[z-a]\n").unwrap();
        std::os::unix::fs::symlink("missing", tree.path().join("broken")).unwrap();
        let files = ripgrep
            .glob(GlobInput {
                cwd: tree.path(),
                pattern: "*.ts",
                limit: 10,
                hidden: false,
                follow: true,
            })
            .await
            .unwrap();
        assert_eq!(files, vec!["visible.ts"]);
    }
}
