//! Object-store maintenance: packing loose objects, pack indexing and temporary pack cleanup.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::support::{FANOUT, LOOSE, TempGuard, mtime_ms, now_ms, p, s};
use super::{
    Git, HOUR_MS, LOOSE_OBJECT_LIMIT, Operation, OperationError, PACK_COUNT_LIMIT, RepoOptions,
    Repository, pack_index_object_ids,
};

impl Git {
    // ---------------------------------------------------------------- objects

    /// `objects.pack`: pack loose objects and combine small packs without dropping any object.
    pub async fn pack(&self, repository: &Repository) -> Result<(), OperationError> {
        let objects = repository.git_directory.join("objects");
        let pack_directory = objects.join("pack");
        let loose = loose_objects(&objects);
        let packs = local_packs(&pack_directory);
        let combine = packs.len() >= PACK_COUNT_LIMIT;
        if loose.len() < LOOSE_OBJECT_LIMIT && !combine {
            return Ok(());
        }
        let lock = repository.git_directory.join("opencode-pack.lock");
        let stale = tokio::fs::metadata(&lock)
            .await
            .map(|m| mtime_ms(&m) < now_ms().saturating_sub(HOUR_MS))
            .unwrap_or(false);
        if stale {
            let _ = tokio::fs::remove_file(&lock).await;
        }
        let acquired = async {
            use tokio::io::AsyncWriteExt;
            let mut f = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
                .await?;
            f.write_all(std::process::id().to_string().as_bytes()).await
        }
        .await
        .is_ok();
        if !acquired {
            return Ok(());
        }
        let _guard = TempGuard(lock);
        sweep_temporary_packs(&pack_directory);
        let mut combined: Vec<(String, Vec<String>)> = Vec::new();
        if combine {
            for pack in &packs {
                let oids = self
                    .pack_index(repository, &pack_directory.join(format!("{pack}.idx")))
                    .await?;
                combined.push((pack.clone(), oids));
            }
        }
        let mut seen = HashSet::new();
        let object_ids: Vec<String> = loose
            .iter()
            .map(|(oid, _)| oid.clone())
            .chain(combined.iter().flat_map(|(_, oids)| oids.iter().cloned()))
            .filter(|oid| seen.insert(oid.clone()))
            .collect();
        if object_ids.is_empty() {
            return Ok(());
        }
        let output = self
            .repository_operation(
                Operation::Pack,
                repository,
                vec![
                    s("-c"),
                    s("pack.threads=2"),
                    s("-c"),
                    s("pack.windowMemory=64m"),
                    s("pack-objects"),
                    s("-q"),
                    s("--non-empty"),
                    p(&pack_directory.join("pack")),
                ],
                RepoOptions {
                    stdin: Some((object_ids.join("\n") + "\n").into_bytes()),
                    ..Default::default()
                },
            )
            .await?;
        let new_packs: Vec<String> = output
            .text
            .split('\n')
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let mut packed = HashSet::new();
        for name in &new_packs {
            packed.extend(
                self.pack_index(repository, &pack_directory.join(format!("pack-{name}.idx")))
                    .await?,
            );
        }
        let missing = object_ids
            .iter()
            .filter(|oid| !packed.contains(*oid))
            .count();
        if missing > 0 {
            return Err(OperationError::new(
                Operation::Pack,
                Some(&repository.git_directory),
                format!(
                    "Packed {} objects but {} are missing; nothing was removed",
                    packed.len(),
                    missing
                ),
            ));
        }
        // Deletion is quick and must not stop halfway.
        for (_, file) in &loose {
            let _ = tokio::fs::remove_file(file).await;
        }
        let new_names: HashSet<String> = new_packs
            .iter()
            .map(|name| format!("pack-{name}"))
            .collect();
        for (pack, _) in combined
            .iter()
            .filter(|(pack, _)| !new_names.contains(pack))
        {
            // The index goes first so readers never see an index without its pack.
            for extension in [".idx", ".pack", ".rev", ".bitmap", ".mtimes"] {
                let _ =
                    tokio::fs::remove_file(pack_directory.join(format!("{pack}{extension}"))).await;
            }
        }
        Ok(())
    }

    async fn pack_index(
        &self,
        repository: &Repository,
        file: &Path,
    ) -> Result<Vec<String>, OperationError> {
        let bytes = tokio::fs::read(file).await.map_err(|cause| {
            OperationError::caused(
                Operation::Pack,
                &repository.git_directory,
                format!("Failed to read {}", file.display()),
                cause,
            )
        })?;
        if let Some(parsed) = pack_index_object_ids(&bytes) {
            return Ok(parsed);
        }
        let output = self
            .repository_operation(
                Operation::Pack,
                repository,
                vec![s("show-index")],
                RepoOptions {
                    stdin: Some(bytes),
                    ..Default::default()
                },
            )
            .await?;
        Ok(output
            .text
            .split('\n')
            .filter_map(|line| line.split(' ').nth(1).map(str::to_string))
            .collect())
    }
}

fn loose_objects(objects: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(objects) else {
        return Vec::new();
    };
    let mut prefixes: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| FANOUT.is_match(name))
        .collect();
    prefixes.sort();
    let mut out = Vec::new();
    for prefix in prefixes {
        let Ok(entries) = std::fs::read_dir(objects.join(&prefix)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if LOOSE.is_match(&name) {
                out.push((format!("{prefix}{name}"), entry.path()));
            }
        }
    }
    out
}

/// Packs with a `.keep` marker or a promisor file belong to someone else's policy and are left alone.
fn local_packs(directory: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let names: HashSet<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut packs: Vec<String> = names
        .iter()
        .filter(|entry| entry.starts_with("pack-") && entry.ends_with(".pack"))
        .map(|entry| entry[..entry.len() - ".pack".len()].to_string())
        .filter(|pack| {
            names.contains(&format!("{pack}.idx"))
                && !names.contains(&format!("{pack}.keep"))
                && !names.contains(&format!("{pack}.promisor"))
        })
        .collect();
    packs.sort();
    packs
}

/// `pack-objects` leftovers (`tmp_*`, packs without an index) older than one hour.
fn sweep_temporary_packs(directory: &Path) {
    let cutoff = now_ms().saturating_sub(HOUR_MS);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let indexed: HashSet<&str> = names
        .iter()
        .filter(|n| n.ends_with(".idx"))
        .map(|n| &n[..n.len() - 4])
        .collect();
    for name in &names {
        let candidate = name.starts_with("tmp_")
            || (name.starts_with("pack-")
                && name.ends_with(".pack")
                && !indexed.contains(&name[..name.len() - 5]));
        if !candidate {
            continue;
        }
        let path = directory.join(name);
        if let Ok(meta) = std::fs::metadata(&path)
            && mtime_ms(&meta) < cutoff
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}
