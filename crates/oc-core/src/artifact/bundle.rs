//! Validate artifact files and prepare provider bundles.

use serde::Deserialize;

use super::{Binding, Cron, Error, Files, MANIFEST_FILE, Manifest, file_map, js_entries};

/// Splits published files into what a provider serves and runs (`readBundle`).
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub entry: String,
    pub manifest: Manifest,
    /// Public files relative to the folder they're served from: path, bytes, content type.
    pub assets: Vec<(String, Vec<u8>, String)>,
    /// The server bundle and migration files, by their path in the artifact. Never served.
    pub server_files: Vec<(String, Vec<u8>)>,
    /// Capabilities a provider needs to publish this bundle.
    pub needs: Vec<String>,
    /// The files saved as the snapshot (the published layout).
    pub published: Vec<(String, Vec<u8>)>,
}

/// `normalizePath`: forward slashes, no leading `./` or `/`, no empty, `.` or `..` segment.
pub fn normalize_path(raw: &str) -> Result<String, Error> {
    let replaced = raw.replace('\\', "/");
    let mut rest = replaced.as_str();
    while let Some(r) = rest.strip_prefix("./") {
        rest = r;
    }
    let trimmed = rest.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(Error::invalid(
            format!(
                "Invalid artifact file path: {}",
                oc_tools::util::js::quote(raw)
            ),
            "files",
        ));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(Error::invalid(
            format!(
                "Artifact file path must stay relative: {}",
                oc_tools::util::js::quote(raw)
            ),
            "files",
        ));
    }
    Ok(segments.join("/"))
}

/// `normalizeFiles`: every file path normalized, at least one file required.
pub(super) fn normalize_files(files: Files) -> Result<Files, Error> {
    if files.is_empty() {
        return Err(Error::invalid(
            "Artifact must include at least one file",
            "files",
        ));
    }
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
    for (raw, content) in files {
        let clean = normalize_path(&raw)?;
        out.push((clean, content));
    }
    Ok(js_entries(out))
}

/// `resolveEntry`: the requested entry when it is one of the files, else `index.html`, `index.md`
/// or the only file.
pub(super) fn resolve_entry(
    files: &[(String, Vec<u8>)],
    requested: Option<&str>,
) -> Result<String, Error> {
    let has = |k: &str| files.iter().any(|(f, _)| f == k);
    if let Some(requested) = requested {
        let clean = normalize_path(requested)?;
        if has(&clean) {
            return Ok(clean);
        }
        return Err(Error::invalid(
            format!("Entry file not found in files: {clean}"),
            "entry",
        ));
    }
    if has("index.html") {
        return Ok("index.html".into());
    }
    if has("index.md") {
        return Ok("index.md".into());
    }
    if files.len() == 1 {
        return Ok(files[0].0.clone());
    }
    Err(Error::invalid(
        "Include \"index.html\" or \"index.md\", or specify \"entry\" when publishing multiple files",
        "entry",
    ))
}

/// `TextDecoder().decode`: lossy UTF-8 without a leading BOM.
pub(super) fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// `detectFileMime`: the extension's type (text, JavaScript and JSON with `; charset=utf-8`), else
/// the sniffed one.
pub(super) fn detect_file_mime(path: &str, bytes: &[u8]) -> String {
    match oc_tools::mime::lookup_str(path) {
        Some(mime)
            if mime.starts_with("text/")
                || mime == "application/javascript"
                || mime == "application/json" =>
        {
            format!("{mime}; charset=utf-8")
        }
        Some(mime) => mime.to_string(),
        None => oc_tools::mime::detect(bytes).to_string(),
    }
}

/// The `artifact.json` of a file set, parsed: its declared manifest (paths normalized) and the
/// migration folders its bindings declare.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedManifest {
    pub manifest: Manifest,
    pub migrations: Vec<String>,
}

/// `readManifest`: reads an `artifact.json` and the paths it declares.
pub fn read_manifest(raw: &[u8]) -> Result<ParsedManifest, Error> {
    #[derive(Deserialize)]
    struct Declared {
        assets: Option<String>,
        server: Option<String>,
        spa: Option<bool>,
        bindings: Option<Vec<Binding>>,
        crons: Option<Vec<Cron>>,
    }
    let declared: Declared = serde_json::from_slice(raw)
        .map_err(|e| Error::invalid(format!("Invalid artifact.json: {e}"), "files"))?;
    let assets = declared.assets.map(|a| normalize_path(&a)).transpose()?;
    let server = declared.server.map(|s| normalize_path(&s)).transpose()?;
    let bindings = declared.bindings.unwrap_or_default();
    let mut migrations = Vec::new();
    for binding in &bindings {
        if let Some(folders) = &binding.migrations {
            for folder in folders {
                migrations.push(normalize_path(folder)?);
            }
        }
    }
    Ok(ParsedManifest {
        manifest: Manifest {
            assets,
            spa: declared.spa.unwrap_or(false),
            server,
            bindings,
            crons: declared.crons.unwrap_or_default(),
        },
        migrations,
    })
}

pub(super) fn within(root: &str, path: &str) -> bool {
    path == root || path.starts_with(&format!("{root}/"))
}

fn invalid_files(reason: impl Into<String>) -> Error {
    Error::invalid(reason, "files")
}

/// Splits published files into what a provider serves and runs. Without `artifact.json` every file
/// is a public asset. With it, only the `assets` folder is public, the server bundle and migrations
/// go to the provider privately, and every other file stays here.
pub fn read_bundle(
    files: &[(String, Vec<u8>)],
    requested: Option<&str>,
    previous: Option<&str>,
) -> Result<Bundle, Error> {
    let Some(raw) = file_map(files, MANIFEST_FILE) else {
        let previous_entry = previous.filter(|p| file_map(files, p).is_some());
        let entry = resolve_entry(files, requested.or(previous_entry))?;
        return Ok(bundle(
            files.to_vec(),
            entry,
            Manifest::default(),
            Vec::new(),
            files.to_vec(),
        ));
    };
    let parsed = read_manifest(raw)?;
    let manifest = parsed.manifest;
    if manifest.assets.is_none() && manifest.server.is_none() {
        return Err(invalid_files(
            "artifact.json must name an assets folder, a server bundle, or both",
        ));
    }
    if manifest.server.is_none() && (!manifest.bindings.is_empty() || !manifest.crons.is_empty()) {
        return Err(invalid_files(
            "artifact.json's bindings and crons need a server bundle",
        ));
    }
    let mut roots: Vec<&str> = Vec::new();
    if let Some(assets) = &manifest.assets {
        roots.push(assets);
    }
    if let Some(server) = &manifest.server {
        roots.push(server);
    }
    for migration in &parsed.migrations {
        roots.push(migration);
    }
    roots.push(MANIFEST_FILE);
    for (i, a) in roots.iter().enumerate() {
        for b in &roots[i + 1..] {
            if within(a, b) || within(b, a) {
                return Err(invalid_files(format!(
                    "artifact.json's {a} and {b} overlap; keep assets, server and migrations apart"
                )));
            }
        }
    }
    let asset_files: Vec<(String, Vec<u8>)> = match &manifest.assets {
        Some(assets) => files
            .iter()
            .filter(|(path, _)| path.starts_with(&format!("{assets}/")))
            .map(|(path, bytes)| (path[assets.len() + 1..].to_string(), bytes.clone()))
            .collect(),
        None => Vec::new(),
    };
    if manifest.assets.is_some() && asset_files.is_empty() {
        return Err(invalid_files(format!(
            "artifact.json's assets folder {} has no files",
            manifest.assets.as_deref().unwrap_or_default()
        )));
    }
    if let Some(server) = &manifest.server
        && file_map(files, server).is_none()
    {
        return Err(invalid_files(format!(
            "artifact.json's server bundle {server} is missing"
        )));
    }
    for migration in &parsed.migrations {
        if !files
            .iter()
            .any(|(path, _)| path.starts_with(&format!("{migration}/")))
        {
            return Err(invalid_files(format!(
                "artifact.json's migrations folder {migration} has no files"
            )));
        }
    }
    let server_files: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter(|(path, _)| {
            manifest.server.as_deref().is_some_and(|s| within(s, path))
                || parsed.migrations.iter().any(|m| within(m, path))
        })
        .cloned()
        .collect();
    if manifest.spa && file_map(&asset_files, "index.html").is_none() {
        return Err(invalid_files(format!(
            "A single-page app needs {}/index.html",
            manifest.assets.as_deref().unwrap_or("its assets folder")
        )));
    }
    let entry = if manifest.spa {
        "index.html".to_string()
    } else if manifest.assets.is_none() {
        manifest
            .server
            .clone()
            .unwrap_or_else(|| MANIFEST_FILE.to_string())
    } else {
        let previous_entry = previous.filter(|p| file_map(&asset_files, p).is_some());
        resolve_entry(&asset_files, requested.or(previous_entry))?
    };
    let published: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter(|(path, _)| {
            path == MANIFEST_FILE
                || manifest.assets.as_deref().is_some_and(|a| within(a, path))
                || server_files.iter().any(|(p, _)| p == path)
        })
        .cloned()
        .collect();
    Ok(bundle(
        asset_files,
        entry,
        manifest,
        server_files,
        published,
    ))
}

/// What a provider gets, the capabilities it needs, and the files saved as the snapshot.
fn bundle(
    assets: Vec<(String, Vec<u8>)>,
    entry: String,
    manifest: Manifest,
    server_files: Vec<(String, Vec<u8>)>,
    published: Vec<(String, Vec<u8>)>,
) -> Bundle {
    let mut needs: Vec<String> = Vec::new();
    let mut push = |need: &str| {
        if !needs.iter().any(|n| n == need) {
            needs.push(need.to_string());
        }
    };
    if !assets.is_empty() {
        push("static");
    }
    if manifest.spa {
        push("spa");
    }
    if manifest.server.is_some() {
        push("server-code");
    }
    for binding in &manifest.bindings {
        push(&binding.kind.clone());
    }
    if !manifest.crons.is_empty() {
        push("cron");
    }
    let assets: Vec<(String, Vec<u8>, String)> = assets
        .into_iter()
        .map(|(path, bytes)| {
            let mime = detect_file_mime(&path, &bytes);
            (path, bytes, mime)
        })
        .collect();
    Bundle {
        entry,
        manifest,
        assets,
        server_files,
        needs,
        published,
    }
}
