//! Manifest file maps: snapshot entries, inline files, and directory reads and replacement.

use std::path::{Path, PathBuf};

use crate::artifact::bundle::decode_text;
use crate::artifact::provider::locale_compare;
use crate::artifact::store::Row;

/// The entry's path in the snapshot, which keeps the files' published layout.
pub(super) fn snapshot_entry(row: &Row) -> String {
    match &row.manifest.assets {
        None => row.entry.clone(),
        Some(assets) => format!("{assets}/{}", row.entry),
    }
}

/// Inlines UTF-8 text up to 64 KiB a file and 256 KiB in all, entry first, and lists the size of
/// the rest.
/// `(inlined, omitted)` of [`inline_files`].
pub(super) type ManifestFiles = (Vec<(String, String)>, Vec<(String, usize)>);

pub(super) fn inline_files(files: &[(String, Vec<u8>)], entry: &str) -> ManifestFiles {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| {
        (b.0 == entry)
            .cmp(&(a.0 == entry))
            .then_with(|| locale_compare(&a.0, &b.0))
    });
    let mut content: Vec<(String, String)> = Vec::new();
    let mut omitted: Vec<(String, usize)> = Vec::new();
    let mut total = 0usize;
    for (path, bytes) in sorted {
        if bytes.len() > 64 * 1024
            || total + bytes.len() > 256 * 1024
            || std::str::from_utf8(bytes).is_err()
        {
            omitted.push((path.clone(), bytes.len()));
            continue;
        }
        content.push((path.clone(), decode_text(bytes)));
        total += bytes.len();
    }
    (content, omitted)
}

/// `replaceDirectoryFiles`: writes the files into a staging directory, then swaps it in for `base`.
pub(super) fn replace_directory_files(
    base: &Path,
    files: &[(String, Vec<u8>)],
) -> std::io::Result<()> {
    let parent = base.parent().unwrap_or(base);
    std::fs::create_dir_all(parent)?;
    let nonce = uuid::Uuid::new_v4();
    let name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staging = parent.join(format!("{name}.staging-{nonce}"));
    let backup = parent.join(format!("{name}.backup-{nonce}"));
    let result = (|| {
        std::fs::create_dir_all(&staging)?;
        for (rel, bytes) in files {
            let mut dest = staging.clone();
            for part in rel.split('/') {
                dest.push(part);
            }
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&dest, bytes)?;
        }
        let existed = std::fs::symlink_metadata(base).is_ok();
        if existed {
            std::fs::rename(base, &backup)?;
        }
        if let Err(e) = std::fs::rename(&staging, base) {
            if existed {
                let _ = std::fs::rename(&backup, base);
            }
            return Err(e);
        }
        if existed {
            let _ = std::fs::remove_dir_all(&backup);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// `readDirectoryFiles`: every file under `base` keyed by its relative path. Upstream reads them
/// concurrently, so a directory's files arrive before its subdirectories' (breadth first, each
/// directory in the order the file system lists it). A missing directory has none.
pub(super) fn read_directory_files(base: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut level: Vec<(PathBuf, String)> = vec![(base.to_path_buf(), String::new())];
    while !level.is_empty() {
        let mut next = Vec::new();
        for (dir, prefix) in level {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    next.push((entry.path(), rel));
                } else if kind.is_file()
                    && let Ok(bytes) = std::fs::read(entry.path())
                {
                    out.push((rel, bytes));
                }
            }
        }
        level = next;
    }
    out
}
