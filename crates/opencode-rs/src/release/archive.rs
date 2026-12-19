//! This platform's release archive: names, checksums, signature verification,
//! safe extraction and downloading.
//!
//! Trust model: `SHA256SUMS` lists archive digests, and `SHA256SUMS.sig` is an
//! Ed25519 signature over the exact `SHA256SUMS` bytes (base64 of
//! `key_id(8 bytes LE) || signature(64 bytes)`; see `UPDATE_SYSTEM.md`). When a
//! verifying key is pinned into the binary (`OPENCODE_RS_RELEASE_PUBKEY` at
//! build time, or a test `Source`), the signature is **required** and checked
//! before any checksum is trusted — a checksum fetched from the same release
//! is integrity, not authenticity, on its own. GitHub's per-asset `digest`
//! and the signed `release-manifest.json` cross-check are defence in depth.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::error::{UpgradeError, error_detail};
use super::github::{Asset, RETRY_NETWORK, Release, client};
use super::version::AppVersion;

/// Bun worker executables shipped next to the main binary in every archive.
pub const WORKERS: [&str; 2] = [
    "opencode-rs-codemode-bun-worker",
    "opencode-rs-bun-fetch-worker",
];

/// The signature asset name in a release.
pub const SIG_ASSET: &str = "SHA256SUMS.sig";
/// The machine-readable manifest asset name in a release.
pub const MANIFEST_ASSET: &str = "release-manifest.json";
/// Hard cap on one archive download (interrupted/hostile bodies cannot fill the disk).
pub const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Download progress, reported per chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

/// Verifies `sig_b64` (base64 `key_id(8 bytes) || Ed25519 signature(64 bytes)`)
/// over the exact `sums` bytes with the pinned verifying key. Also verifies
/// `key_id == SHA-256(pubkey)[0..8]` so mismatched keys fail clearly.
pub fn verify_signature(pubkey: &[u8; 32], sums: &[u8], sig_b64: &str) -> Result<(), String> {
    use base64::Engine;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let compact: String = sig_b64.chars().filter(|c| !c.is_whitespace()).collect();
    let raw = base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| format!("signature is not valid base64: {e}"))?;
    if raw.len() != 72 {
        return Err(format!(
            "signature has {} bytes, expected 72 (8-byte key id + 64-byte Ed25519 signature)",
            raw.len()
        ));
    }
    let expected_id = super::release_key_id(pubkey);
    if raw[0..8] != expected_id {
        return Err(format!(
            "signature key id {} does not match pinned release key id {}",
            hex::encode(&raw[0..8]),
            hex::encode(expected_id)
        ));
    }
    let key = VerifyingKey::from_bytes(pubkey)
        .map_err(|e| format!("pinned release key is invalid: {e}"))?;
    let sig = Signature::from_bytes(raw[8..72].try_into().unwrap());
    key.verify(sums, &sig)
        .map_err(|_| "Ed25519 signature over SHA256SUMS does not verify".to_string())
}

/// The release platform this binary was built for. `OPENCODE_RS_RELEASE_PLATFORM` at build time overrides it, so a
/// variant build (`release-glibc2.17.yml`: `linux-x64-glibc2.17`) upgrades to the same variant.
pub const PLATFORM: Option<&str> = match option_env!("OPENCODE_RS_RELEASE_PLATFORM") {
    Some(p) if !p.is_empty() => Some(p),
    _ => {
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some("linux-x64")
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Some("linux-arm64")
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some("darwin-arm64")
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            Some("windows-x64")
        } else {
            None
        }
    }
};

pub fn unsupported_platform() -> UpgradeError {
    UpgradeError::new(
        "No opencode-rs release for this platform",
        format!(
            "opencode-rs releases are built for Linux (x86_64, ARM64), macOS on Apple silicon and Windows (x86_64); this is {} {}.",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        "Build opencode-rs from source: cargo build --release -p opencode-rs",
    )
}

/// `opencode-rs-<tag>-<platform>.tar.gz` (`.zip` on Windows).
pub fn archive_name(tag: &str, platform: &str) -> String {
    let ext = if platform.starts_with("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("opencode-rs-{tag}-{platform}.{ext}")
}

/// The binary inside the archive: `opencode-rs-<tag>-<platform>/opencode-rs` (`opencode-rs.exe` on Windows).
pub fn binary_entry(tag: &str, platform: &str) -> String {
    let exe = if platform.starts_with("windows") {
        "opencode-rs.exe"
    } else {
        "opencode-rs"
    };
    format!("opencode-rs-{tag}-{platform}/{exe}")
}

/// The checksum `SHA256SUMS` (`sha256sum` output) lists for `name`.
pub fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start();
        let file = file.strip_prefix('*').unwrap_or(file);
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

fn exe_name(platform: &str) -> &'static str {
    if platform.starts_with("windows") {
        "opencode-rs.exe"
    } else {
        "opencode-rs"
    }
}

/// Every file name a release archive may contain (besides its top directory).
pub fn expected_files(platform: &str) -> Vec<String> {
    let exe = exe_name(platform);
    let mut v = vec![exe.to_string()];
    for w in WORKERS {
        v.push(if platform.starts_with("windows") {
            format!("{w}.exe")
        } else {
            w.to_string()
        });
    }
    v.push("LICENSE".into());
    v.push("LICENSE-opencode".into());
    v.push("VERSION".into());
    v
}

/// Required executable file names inside a release archive (main CLI + both workers).
pub fn required_executables(platform: &str) -> Vec<String> {
    let mut v = vec![exe_name(platform).to_string()];
    for w in WORKERS {
        v.push(if platform.starts_with("windows") {
            format!("{w}.exe")
        } else {
            w.to_string()
        });
    }
    v
}

fn unsafe_entry_name(name: &str) -> bool {
    name.starts_with('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.split('/').any(|p| p == "..")
}

/// One tar entry: (name, typeflag, data). Directories carry no data.
fn tar_scan(tar: &[u8]) -> Result<Vec<(String, u8, Vec<u8>)>, String> {
    fn cstr(b: &[u8]) -> String {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b[..end]).into_owned()
    }
    fn octal(b: &[u8]) -> Result<u64, String> {
        let s = cstr(b).trim().to_string();
        if s.is_empty() {
            return Ok(0);
        }
        u64::from_str_radix(&s, 8).map_err(|_| "invalid tar octal field".to_string())
    }
    let mut out = Vec::new();
    let mut offset = 0usize;
    let mut long_name: Option<String> = None;
    let mut pax_path: Option<String> = None;
    while offset + 512 <= tar.len() {
        let header = &tar[offset..offset + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let size = octal(&header[124..136])? as usize;
        let kind = header[156];
        let data_start = offset + 512;
        let data_end = data_start
            .checked_add(size)
            .filter(|e| *e <= tar.len())
            .ok_or("truncated tar entry")?;
        let data = &tar[data_start..data_end];
        let mut name = cstr(&header[0..100]);
        if &header[257..262] == b"ustar" {
            let prefix = cstr(&header[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        match kind {
            b'L' => long_name = Some(cstr(data)),
            b'x' => {
                for rec in String::from_utf8_lossy(data).split('\n') {
                    if let Some(path) = rec
                        .split_once(' ')
                        .and_then(|(_, kv)| kv.strip_prefix("path="))
                    {
                        pax_path = Some(path.to_string());
                    }
                }
            }
            b'g' => {}
            0 | b'0' | b'7' | b'5' => {
                let path = pax_path.take().or_else(|| long_name.take()).unwrap_or(name);
                out.push((path, kind, data.to_vec()));
            }
            other => {
                return Err(format!(
                    "unsupported tar entry type {} (only regular files and directories are accepted)",
                    other as char
                ));
            }
        }
        offset = data_start + size.div_ceil(512) * 512;
    }
    Ok(out)
}

/// Validates and extracts every expected file from a release archive.
///
/// Safety: entry names must be exactly `<top>/<expected file>` (or the top
/// directory itself); nothing is written to disk here, and the caller installs
/// by allowlisted file name only — path traversal, absolute paths, duplicate
/// entries, symlinks and unexpected payloads are all refused.
pub fn extract_all(
    archive: &[u8],
    tag: &str,
    platform: &str,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    use std::io::Read;
    let top = format!("opencode-rs-{tag}-{platform}");
    let expected = expected_files(platform);
    let raw: Vec<(String, Vec<u8>)> = if platform.starts_with("windows") {
        let entries = oc_plugin::zip::list_entries(archive)?;
        let mut v = Vec::new();
        for entry in entries {
            if entry.is_symlink {
                return Err(format!("archive contains symlink entry: {}", entry.name));
            }
            if entry.is_dir {
                continue;
            }
            let data = oc_plugin::zip::extract(archive, &entry.name)?
                .ok_or_else(|| format!("missing zip entry payload: {}", entry.name))?;
            v.push((entry.name, data));
        }
        v
    } else {
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(archive)
            .read_to_end(&mut tar)
            .map_err(|e| format!("not a gzip archive: {e}"))?;
        tar_scan(&tar)?
            .into_iter()
            .filter(|(_, kind, _)| *kind != b'5')
            .map(|(name, _, data)| (name, data))
            .collect()
    };
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, data) in raw {
        let name = name.strip_prefix("./").unwrap_or(&name).to_string();
        if unsafe_entry_name(&name) {
            return Err(format!("unsafe archive entry name: {name}"));
        }
        if name == top || name == format!("{top}/") {
            continue;
        }
        let Some(file) = name.strip_prefix(&format!("{top}/")) else {
            return Err(format!("archive entry outside {top}/: {name}"));
        };
        if !expected.iter().any(|e| e == file) {
            return Err(format!("unexpected file in archive: {name}"));
        }
        if out.iter().any(|(f, _)| f == file) {
            return Err(format!("duplicate archive entry: {name}"));
        }
        out.push((file.to_string(), data));
    }
    match out.iter().find(|(f, _)| f == exe_name(platform)) {
        Some((_, b)) if !b.is_empty() => Ok(out),
        Some(_) => Err(format!("{} is empty", exe_name(platform))),
        None => Err(format!(
            "{} is missing from the archive",
            binary_entry(tag, platform)
        )),
    }
}

/// The executable from a release archive (in memory).
#[cfg_attr(not(all(test, feature = "upstream-fixtures")), allow(dead_code))]
pub fn extract(archive: &[u8], tag: &str, platform: &str) -> Result<Vec<u8>, String> {
    let exe = exe_name(platform);
    extract_all(archive, tag, platform)?
        .into_iter()
        .find(|(f, _)| f == exe)
        .map(|(_, b)| b)
        .ok_or_else(|| {
            format!(
                "{} is missing from the archive",
                binary_entry(tag, platform)
            )
        })
}

fn asset_request(asset: &Asset, token: Option<&str>, timeout: Duration) -> reqwest::RequestBuilder {
    if let Some(tok) = token {
        let url = asset.api_url.as_deref().unwrap_or(&asset.url);
        client()
            .get(url)
            .header("accept", "application/octet-stream")
            .header("x-github-api-version", "2022-11-28")
            .header("authorization", format!("Bearer {tok}"))
            .timeout(timeout)
    } else {
        client().get(&asset.url).timeout(timeout)
    }
}

fn asset_http_error(
    what: &str,
    version: &AppVersion,
    status: u16,
    authenticated: bool,
) -> UpgradeError {
    match status {
        401 => UpgradeError::new(
            "GitHub authentication failed",
            format!(
                "Downloading {what} for opencode-rs {version} returned HTTP 401 (invalid or expired token)."
            ),
            "Refresh or unset GITHUB_TOKEN / GH_TOKEN, then run opencode-rs upgrade again.",
        ),
        403 if authenticated => UpgradeError::new(
            format!("Could not download opencode-rs {version}"),
            format!("Downloading {what} returned HTTP 403 (insufficient permissions)."),
            "Ensure GITHUB_TOKEN / GH_TOKEN has read access to repository releases.",
        ),
        _ => UpgradeError::new(
            format!("Could not download opencode-rs {version}"),
            format!("Downloading {what} returned HTTP {status}."),
            RETRY_NETWORK,
        ),
    }
}

async fn get_bytes(
    asset: &Asset,
    what: &str,
    version: &AppVersion,
    token: Option<&str>,
) -> Result<Vec<u8>, UpgradeError> {
    let failed = |detail: String| {
        UpgradeError::new(
            format!("Could not download opencode-rs {version}"),
            detail,
            RETRY_NETWORK,
        )
    };
    let res = asset_request(asset, token, Duration::from_secs(10 * 60))
        .send()
        .await
        .map_err(|e| failed(error_detail(&e)))?;
    if !res.status().is_success() {
        return Err(asset_http_error(
            what,
            version,
            res.status().as_u16(),
            token.is_some(),
        ));
    }
    res.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| failed(error_detail(&e)))
}

/// Downloads and verifies this platform's archive into a temporary file,
/// then returns its bytes. A pinned Ed25519 `trusted_key` is **mandatory**:
/// `SHA256SUMS.sig` is verified over the exact `SHA256SUMS` bytes before any
/// checksum or manifest is trusted. `release-manifest.json` (when published)
/// cross-checks the tag, archive digest, and byte size. Progress is reported
/// per chunk and `cancel` aborts promptly; the temporary file is always removed.
#[allow(clippy::too_many_arguments)]
pub async fn download_verified(
    release: &Release,
    platform: &str,
    trusted_key: &[u8; 32],
    token: Option<&str>,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: &AtomicBool,
) -> Result<Vec<u8>, UpgradeError> {
    use sha2::Digest;
    let v = &release.version;
    let name = archive_name(&release.tag, platform);
    let manual = format!(
        "Download it from {} and replace the binary yourself, or build opencode-rs from source.",
        release.page
    );
    let asset = release.asset(&name).ok_or_else(|| {
        UpgradeError::new(
            format!("opencode-rs {v} has no download for {platform}"),
            format!("The release has no {name}."),
            manual.clone(),
        )
    })?;
    let unverified = |detail: String| {
        UpgradeError::new(
            format!("opencode-rs {v} cannot be verified"),
            detail,
            manual.clone(),
        )
    };
    let sums_asset = release
        .asset("SHA256SUMS")
        .ok_or_else(|| unverified("The release has no SHA256SUMS file.".into()))?;
    let sums = get_bytes(sums_asset, "SHA256SUMS", v, token).await?;
    let sig_asset = release
        .asset(SIG_ASSET)
        .ok_or_else(|| unverified(format!("The release has no {SIG_ASSET} file.")))?;
    let sig = get_bytes(sig_asset, SIG_ASSET, v, token).await?;
    verify_signature(trusted_key, &sums, &String::from_utf8_lossy(&sig))
        .map_err(|e| unverified(format!("{e}. Refusing to trust this release's checksums.")))?;
    let expected = checksum_for(&String::from_utf8_lossy(&sums), &name)
        .ok_or_else(|| unverified(format!("SHA256SUMS has no entry for {name}.")))?;
    let mut manifest_size: Option<u64> = None;
    if let Some(manifest) = release.asset(MANIFEST_ASSET) {
        let bytes = get_bytes(manifest, MANIFEST_ASSET, v, token).await?;
        let doc: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| unverified(format!("{MANIFEST_ASSET} is not valid JSON: {e}")))?;
        if let Some(mtag) = doc.get("tag").and_then(|t| t.as_str())
            && mtag != release.tag
        {
            return Err(unverified(format!(
                "{MANIFEST_ASSET} is for tag {mtag}, not {}.",
                release.tag
            )));
        }
        let entry = doc
            .pointer("/artifacts")
            .and_then(|a| a.as_array())
            .and_then(|items| {
                items
                    .iter()
                    .find(|i| i.get("name").and_then(|n| n.as_str()) == Some(name.as_str()))
            })
            .ok_or_else(|| unverified(format!("{MANIFEST_ASSET} has no entry for {name}.")))?;
        let want = entry
            .get("sha256")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if want != expected {
            return Err(unverified(format!(
                "{MANIFEST_ASSET} disagrees with SHA256SUMS for {name}."
            )));
        }
        manifest_size = entry.get("size").and_then(|s| s.as_u64());
    }
    // Stream to a temporary file, hashing as we go.
    let failed = |detail: String| {
        UpgradeError::new(
            format!("Could not download opencode-rs {v}"),
            detail,
            RETRY_NETWORK,
        )
    };
    let tmp = std::env::temp_dir().join(format!(
        "opencode-rs-upgrade-{}-{:08x}.bin",
        std::process::id(),
        rand::random::<u32>()
    ));
    let download = async {
        let mut res = asset_request(asset, token, Duration::from_secs(10 * 60))
            .send()
            .await
            .map_err(|e| failed(error_detail(&e)))?;
        if !res.status().is_success() {
            return Err(asset_http_error(
                &name,
                v,
                res.status().as_u16(),
                token.is_some(),
            ));
        }
        let total = res.content_length();
        let mut file = tokio::fs::File::create(&tmp)
            .await
            .map_err(|e| failed(format!("could not create a temporary file: {e}")))?;
        let mut hasher = sha2::Sha256::new();
        let mut downloaded: u64 = 0;
        while let Some(chunk) = res.chunk().await.map_err(|e| failed(error_detail(&e)))? {
            if cancel.load(Ordering::Relaxed) {
                return Err(UpgradeError::new(
                    "Update cancelled",
                    "The download was cancelled. Nothing was installed.",
                    "Run opencode-rs upgrade again to retry.",
                ));
            }
            downloaded += chunk.len() as u64;
            if downloaded > MAX_ARCHIVE_BYTES {
                return Err(failed(format!(
                    "Downloading {name} exceeded the {} MiB safety limit.",
                    MAX_ARCHIVE_BYTES / 1024 / 1024
                )));
            }
            hasher.update(&chunk);
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
                .await
                .map_err(|e| failed(format!("writing the download failed: {e}")))?;
            progress(Progress { downloaded, total });
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await.ok();
        Ok((hex::encode(hasher.finalize()), downloaded))
    }
    .await;
    let (actual, size) = match download {
        Ok(pair) => pair,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
    };
    if let Some(want_size) = manifest_size
        && want_size != size
    {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(unverified(format!(
            "{MANIFEST_ASSET} expected {want_size} bytes for {name}, but downloaded {size} bytes."
        )));
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase);
    for want in std::iter::once(&expected).chain(digest.as_ref()) {
        if *want != actual {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(UpgradeError::new(
                format!("Checksum mismatch for {name}"),
                format!(
                    "Expected sha256 {want}, but the download has {actual}. Nothing was installed."
                ),
                "Run opencode-rs upgrade again. If it keeps failing, report it at https://github.com/Mohak-Singhal/opencode-rust/issues.",
            ));
        }
    }
    let bytes = tokio::fs::read(&tmp).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        failed(format!("reading the download failed: {e}"))
    })?;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(bytes)
}

/// Signature-verified download wrapper with no progress/cancel callbacks.
#[cfg_attr(not(all(test, feature = "upstream-fixtures")), allow(dead_code))]
pub async fn download(
    release: &Release,
    platform: &str,
    trusted_key: &[u8; 32],
) -> Result<Vec<u8>, UpgradeError> {
    download_verified(
        release,
        platform,
        trusted_key,
        None,
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
}
