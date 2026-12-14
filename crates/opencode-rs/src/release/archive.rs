//! This platform's release archive: names, checksums, extraction and downloading.

use std::time::Duration;

use super::error::{UpgradeError, error_detail};
use super::github::{RETRY_NETWORK, Release, client};
use super::version::Version;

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

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The executable from a release archive (in memory).
pub fn extract(archive: &[u8], tag: &str, platform: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let entry = binary_entry(tag, platform);
    let found = if platform.starts_with("windows") {
        oc_plugin::zip::extract(archive, &entry)?
    } else {
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(archive)
            .read_to_end(&mut tar)
            .map_err(|e| format!("not a gzip archive: {e}"))?;
        let entries = oc_persistent_pty::binary::tar_entries(&tar)?;
        entries
            .into_iter()
            .find(|(name, _)| name.strip_prefix("./").unwrap_or(name) == entry)
            .map(|(_, data)| data.to_vec())
    };
    match found {
        Some(b) if !b.is_empty() => Ok(b),
        Some(_) => Err(format!("{entry} is empty")),
        None => Err(format!("{entry} is missing from the archive")),
    }
}

async fn get_bytes(url: &str, what: &str, version: &Version) -> Result<Vec<u8>, UpgradeError> {
    let failed = |detail: String| {
        UpgradeError::new(
            format!("Could not download opencode-rs {version}"),
            detail,
            RETRY_NETWORK,
        )
    };
    let res = client()
        .get(url)
        .timeout(Duration::from_secs(10 * 60))
        .send()
        .await
        .map_err(|e| failed(error_detail(&e)))?;
    if !res.status().is_success() {
        return Err(failed(format!(
            "Downloading {what} returned HTTP {}.",
            res.status().as_u16()
        )));
    }
    res.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| failed(error_detail(&e)))
}

/// Downloads this platform's archive and `SHA256SUMS`, checks the archive and returns the executable in it.
pub async fn download(release: &Release, platform: &str) -> Result<Vec<u8>, UpgradeError> {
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
    let sums = release
        .asset("SHA256SUMS")
        .ok_or_else(|| unverified("The release has no SHA256SUMS file.".into()))?;
    let sums = get_bytes(&sums.url, "SHA256SUMS", v).await?;
    let expected = checksum_for(&String::from_utf8_lossy(&sums), &name)
        .ok_or_else(|| unverified(format!("SHA256SUMS has no entry for {name}.")))?;
    let archive = get_bytes(&asset.url, &name, v).await?;
    let actual = sha256_hex(&archive);
    let digest = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase);
    for want in std::iter::once(&expected).chain(digest.as_ref()) {
        if *want != actual {
            return Err(UpgradeError::new(
                format!("Checksum mismatch for {name}"),
                format!(
                    "Expected sha256 {want}, but the download has {actual}. Nothing was installed."
                ),
                "Run opencode-rs upgrade again. If it keeps failing, report it at https://github.com/sphinxid/opencode-rs/issues.",
            ));
        }
    }
    extract(&archive, &release.tag, platform).map_err(|e| {
        UpgradeError::new(
            format!("Could not unpack {name}"),
            e,
            "Run opencode-rs upgrade again.",
        )
    })
}
