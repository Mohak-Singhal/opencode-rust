//! Unit tests for daemon binary resolution: platform suffixes, URLs, integrity strings, tar extraction and install layout.

use super::*;

fn tar_header(name: &str, size: usize, kind: u8) -> Vec<u8> {
    let mut h = vec![0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    let size = format!("{size:011o}\0");
    h[124..136].copy_from_slice(size.as_bytes());
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h
}

fn tar_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in entries {
        tar.extend(tar_header(name, data.len(), b'0'));
        tar.extend_from_slice(data);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    }
    tar.extend(vec![0u8; 1024]);
    tar
}

#[test]
fn suffixes() {
    assert_eq!(
        suffix_for("linux", "x86_64", false).as_deref(),
        Some("linux-x64-gnu")
    );
    assert_eq!(
        suffix_for("linux", "aarch64", true).as_deref(),
        Some("linux-arm64-musl")
    );
    assert_eq!(
        suffix_for("macos", "aarch64", false).as_deref(),
        Some("darwin-arm64")
    );
    assert_eq!(
        suffix_for("macos", "x86_64", true).as_deref(),
        Some("darwin-x64")
    );
    assert_eq!(
        suffix_for("windows", "x86_64", false).as_deref(),
        Some("win32-x64")
    );
    assert_eq!(
        suffix_for("windows", "aarch64", false).as_deref(),
        Some("win32-arm64")
    );
    assert_eq!(suffix_for("freebsd", "x86_64", false), None);
    assert_eq!(suffix_for("linux", "riscv64", false), None);
    for p in PACKAGES {
        assert!(p.integrity.starts_with("sha512-"));
        assert_eq!(p.sha256.len(), 64);
    }
}

#[test]
fn urls_and_paths() {
    assert_eq!(
        tarball_url("https://registry.npmjs.org/", "linux-x64-gnu", VERSION),
        "https://registry.npmjs.org/@opencode/pty-linux-x64-gnu/-/pty-linux-x64-gnu-0.6.0.tgz"
    );
    assert_eq!(
        install_path(Path::new("/c/bin"), VERSION, PACKAGES[4].sha256),
        PathBuf::from("/c/bin/opencode-pty/0.6.0-3a781ac5ff8bc189").join(EXECUTABLE)
    );
    assert_eq!(PACKAGES.len(), 8);
}

#[test]
fn integrity_format() {
    assert_eq!(
        integrity_of(b""),
        "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg=="
    );
}

#[test]
fn tar_extraction() {
    let tar = tar_with(&[
        ("package/LICENSE", b"MIT"),
        (TARBALL_ENTRY, b"\x7fELFbinary"),
    ]);
    let entries = tar_entries(&tar).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].0, TARBALL_ENTRY);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &tar).unwrap();
    let tgz = gz.finish().unwrap();
    assert_eq!(
        extract_entry(&tgz, TARBALL_ENTRY).unwrap().unwrap(),
        b"\x7fELFbinary"
    );
    assert_eq!(extract_entry(&tgz, "package/missing").unwrap(), None);
    assert!(extract_entry(b"not gzip", TARBALL_ENTRY).is_err());
}

#[test]
fn tar_long_names() {
    let long = format!("package/{}/file", "d".repeat(120));
    let mut tar = Vec::new();
    tar.extend(tar_header("././@LongLink", long.len() + 1, b'L'));
    let mut name = long.clone().into_bytes();
    name.push(0);
    tar.extend_from_slice(&name);
    tar.resize(tar.len().div_ceil(512) * 512, 0);
    tar.extend(tar_header("truncated", 2, b'0'));
    tar.extend_from_slice(b"hi");
    tar.resize(tar.len().div_ceil(512) * 512, 0);
    let entries = tar_entries(&tar).unwrap();
    assert_eq!(entries, vec![(long, &b"hi"[..])]);
}

#[cfg(unix)]
#[test]
fn install_layout_and_validation() {
    let root = std::env::temp_dir().join(format!("oc-pty-bin-{}", uuid::Uuid::new_v4()));
    let bytes = b"#!/bin/sh\necho hi\n";
    let sha = sha256_hex(bytes);
    let directory = root
        .join("opencode-pty")
        .join(format!("{VERSION}-{}", &sha[..16]));
    private_directory(&directory).unwrap();
    let destination = directory.join("opencode-pty");
    assert!(!validate_if_present(&destination, &sha).unwrap());
    write_atomic(&directory, &destination, bytes, &sha).unwrap();
    assert!(validate_if_present(&destination, &sha).unwrap());
    assert_eq!(destination, install_path(&root, VERSION, &sha));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&destination)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let err = validate(&destination, &"0".repeat(64)).unwrap_err();
    assert_eq!(
        err,
        format!(
            "Cached opencode-pty checksum mismatch: {}",
            destination.display()
        )
    );
    // Symlinked directories are refused.
    let link = root.join("link");
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    assert_eq!(
        private_directory(&link).unwrap_err(),
        format!("Unsafe opencode-pty directory: {}", link.display())
    );
    let _ = std::fs::remove_dir_all(&root);
}
