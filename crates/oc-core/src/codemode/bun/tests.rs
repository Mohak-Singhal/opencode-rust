//! Unit tests for `codemode::bun`.

use super::glob::{glob_matches_with_dot, walk_glob};
use super::*;

#[test]
fn glob_walk_returns_matching_files_and_honors_dot() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/a.rs"), "a").unwrap();
    fs::write(dir.path().join("src/.hidden.rs"), "b").unwrap();

    let mut plain = Vec::new();
    walk_glob(
        dir.path(),
        Path::new(""),
        usize::MAX,
        false,
        &mut |rel, kind| {
            let shown = rel.to_string_lossy().replace('\\', "/");
            if kind.is_file() && glob_matches_with_dot("**/*.rs", &shown, false) {
                plain.push(shown);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(plain, ["src/a.rs"]);

    let mut dot = Vec::new();
    walk_glob(
        dir.path(),
        Path::new(""),
        usize::MAX,
        true,
        &mut |rel, kind| {
            let shown = rel.to_string_lossy().replace('\\', "/");
            if kind.is_file() && glob_matches_with_dot("**/*.rs", &shown, true) {
                dot.push(shown);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(dot.len(), 2);
}

#[test]
fn file_type_uses_requested_type_and_extension_defaults() {
    assert_eq!(mime("note.txt", None), "text/plain;charset=utf-8");
    assert_eq!(mime("note.wasm", None), "application/wasm");
    assert_eq!(mime("note.bin", None), "application/octet-stream");
    assert_eq!(
        mime("note.txt", Some(&HostValue::String("custom/x".into()))),
        "custom/x"
    );
}
