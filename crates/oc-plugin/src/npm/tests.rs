//! Unit tests for `npm`.

use super::*;

#[test]
fn parses_specs() {
    assert_eq!(
        parse("pkg"),
        Some(Target::Registry {
            name: "pkg".into(),
            spec: "latest".into(),
            mutable: true
        })
    );
    assert_eq!(
        parse("pkg@1.2.3"),
        Some(Target::Registry {
            name: "pkg".into(),
            spec: "1.2.3".into(),
            mutable: false
        })
    );
    assert_eq!(
        parse("pkg@^1.2"),
        Some(Target::Registry {
            name: "pkg".into(),
            spec: "^1.2".into(),
            mutable: true
        })
    );
    assert_eq!(
        parse("@scope/pkg@beta"),
        Some(Target::Registry {
            name: "@scope/pkg".into(),
            spec: "beta".into(),
            mutable: true
        })
    );
    assert_eq!(
        parse("@scope/pkg"),
        Some(Target::Registry {
            name: "@scope/pkg".into(),
            spec: "latest".into(),
            mutable: true
        })
    );
    assert!(
        matches!(parse("git+https://github.com/a/b.git"), Some(Target::Git { name: None, ref slug, mutable: true }) if slug == "b")
    );
    assert!(matches!(
        parse("github:a/b#0123456789abcdef0123456789abcdef01234567"),
        Some(Target::Git { mutable: false, .. })
    ));
    assert!(matches!(parse("a/b"), Some(Target::Git { .. })));
    assert!(
        matches!(parse("x@git+https://h/a/repo.git"), Some(Target::Git { name: Some(ref n), .. }) if n == "x")
    );
    assert_eq!(parse("file:../x"), None);
    assert_eq!(parse("Bad Name"), None);
    assert_eq!(parse("x@npm:y"), None);
}

#[test]
fn cache_keys() {
    assert_eq!(cache_key("pkg"), "pkg@latest");
    assert_eq!(cache_key("@s/p@1.0.0"), "@s/p@1.0.0");
    let git = cache_key("git+https://github.com/a/my%20repo.git#main");
    assert!(git.starts_with("git-my-repo-"), "{git}");
    assert_eq!(git.len(), "git-my-repo-".len() + 12);
}

#[test]
fn generations_and_collect() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for g in ["1", "2", "3", "notes"] {
        std::fs::create_dir(root.join(g)).unwrap();
    }
    std::fs::create_dir(root.join(".staging-5-abc")).unwrap();
    assert_eq!(Npm::generations(root), vec![1, 2, 3]);
    assert_eq!(Npm::current(root), Some(root.join("3")));
    Npm::collect(root);
    let mut left: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["2", "3", "notes"]);
}

/// 2.4.1 (#65056): a generation with a `<generation>.rejected` marker is skipped, so the one before it is
/// current again; stale markers are collected like generations.
#[test]
fn skips_rejected_generations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let old = now_ms() - RETENTION.as_millis() - 1_000;
    let gens = [old - 2, old - 1, old, now_ms()];
    for g in gens {
        std::fs::create_dir(root.join(g.to_string())).unwrap();
    }
    std::fs::write(root.join(format!("{}.rejected", gens[3])), "").unwrap();
    std::fs::write(root.join(format!("{}.rejected", gens[0])), "").unwrap();
    std::fs::create_dir(root.join("+5")).unwrap();
    assert_eq!(Npm::generations(root), vec![gens[1], gens[2]]);
    assert_eq!(Npm::current(root), Some(root.join(gens[2].to_string())));
    Npm::collect(root);
    let mut left: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    left.sort();
    let mut expected = vec![
        "+5".to_string(),
        gens[1].to_string(),
        gens[2].to_string(),
        gens[3].to_string(),
        format!("{}.rejected", gens[3]),
    ];
    expected.sort();
    assert_eq!(left, expected);
    // Only the marker hides a generation: without it the newest is current again.
    std::fs::remove_file(root.join(format!("{}.rejected", gens[3]))).unwrap();
    assert_eq!(Npm::current(root), Some(root.join(gens[3].to_string())));
}

#[test]
fn resolve_reads_layout() {
    let dir = tempfile::tempdir().unwrap();
    let npm = Npm::new(dir.path(), dir.path().join("locks"));
    let (missing, exists) = npm.resolve("pkg@1.0.0");
    assert!(!exists);
    assert!(
        Path::new(&missing.directory).ends_with("npm/pkg@1.0.0/node_modules/pkg"),
        "{}",
        missing.directory
    );
    let package = dir.path().join("npm/pkg@1.0.0/17/node_modules/pkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    let (found, exists) = npm.resolve("pkg@1.0.0");
    assert!(exists);
    assert_eq!(found.version.as_deref(), Some("1.0.0"));
    assert_eq!(found.revision.as_deref(), Some("1.0.0"));
}
