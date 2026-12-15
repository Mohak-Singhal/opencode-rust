//! Project icon discovery (`core/src/project/icon.ts`): the first small image a repository ships
//! (Xcode asset catalogs, Icon Composer bundles, Tauri/Electron build icons, favicons, logos),
//! stored as a `data:` URL in `project.icon_url`.

use std::path::{Path, PathBuf};

use base64::Engine;
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::bus::Bus;

/// Largest image (and data URL) an icon may be.
const MAX_BYTES: u64 = 64 * 1024;
const MAX_URL: usize = 64 * 1024;
const IMAGES: &[&str] = &[".svg", ".png", ".ico", ".jpg", ".jpeg", ".webp"];

static WINDOWS_ICON: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^icon-(\d+)\.png$").expect("constant regex"));
static COLOR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(gray|srgb|display-p3):([\d.,]+)$").expect("constant regex"));

/// `CANDIDATES`, in preference order.
fn candidates() -> Vec<String> {
    let mut out = vec![
        "Assets.xcassets/AppIcon.appiconset".to_string(),
        "ios/App/Assets.xcassets/AppIcon.appiconset".to_string(),
    ];
    for base in [
        "assets/app-icon",
        "build/icon",
        "src-tauri/icons/icon",
        "resources/icon",
        "icons/icon",
        "extension/icons/icon",
    ] {
        out.push(format!("{base}.svg"));
        out.push(format!("{base}.png"));
    }
    for file in [
        "favicon.svg",
        "icon.svg",
        "favicon.png",
        "apple-touch-icon.png",
        "icon.png",
        "favicon.ico",
    ] {
        for dir in ["public/", "app/", "src/app/", "site/public/", ""] {
            out.push(format!("{dir}{file}"));
        }
    }
    for base in ["assets/icon", "assets/logo", "public/logo", "logo"] {
        out.push(format!("{base}.svg"));
        out.push(format!("{base}.png"));
    }
    out
}

/// A discovered icon: its path relative to the project root and its `data:` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    pub path: String,
    pub url: String,
}

/// `path.extname(file).toLowerCase()`.
fn extname(file: &Path) -> String {
    file.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn contains(root: &Path, file: &Path) -> bool {
    oc_git::paths::contains(root, file)
}

fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `read`: a regular file inside the root, with an allowed extension, of 1 byte to 64 KiB.
fn read(root: &Path, name: &Path, extensions: &[&str]) -> Option<(PathBuf, Vec<u8>)> {
    let file = oc_util::fs::canonicalize(name).ok()?;
    if file == root || !contains(root, &file) || !extensions.contains(&extname(&file).as_str()) {
        return None;
    }
    let info = std::fs::metadata(&file).ok()?;
    if !info.is_file() || info.len() == 0 || info.len() > MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(&file).ok()?;
    (!bytes.is_empty() && bytes.len() as u64 <= MAX_BYTES).then_some((file, bytes))
}

fn mime(file: &Path) -> &'static str {
    match extname(file).as_str() {
        ".ico" => "image/x-icon",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".json" => "application/json",
        _ => "application/octet-stream",
    }
}

fn data_url(file: &Path, bytes: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        mime(file),
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// JS `String(number)` for the small values a backdrop uses.
fn js_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e21 {
        return format!("{}", value as i64);
    }
    if value != 0.0 && value.abs() < 1e-6 {
        return format!("{value:e}");
    }
    format!("{value}")
}

/// JS `Number(text)` for the digits-and-dots fields of a Composer color.
fn js_parse(text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// `{solid?, "linear-gradient"?}` of a Composer manifest.
#[derive(Debug, Default)]
struct Fill {
    solid: Option<String>,
    gradient: Option<Vec<String>>,
}

/// `backdrop`: wrap a Composer SVG layer in its fill, embedding the layer as an image so its
/// content stays in an inert image document.
fn backdrop(url: &str, fill: Option<&Fill>) -> String {
    let colors: Vec<String> = match fill {
        Some(Fill {
            solid: Some(solid), ..
        }) if !solid.is_empty() => vec![solid.clone()],
        Some(Fill {
            gradient: Some(gradient),
            ..
        }) => gradient.clone(),
        _ => Vec::new(),
    };
    let colors: Vec<Option<String>> = colors
        .iter()
        .map(|color| {
            let found = COLOR.captures(color)?;
            let space = found.get(1)?.as_str();
            let values: Vec<f64> = found.get(2)?.as_str().split(',').map(js_parse).collect();
            let expected = if space == "gray" { 2 } else { 4 };
            if values.len() != expected
                || values
                    .iter()
                    .any(|n| !n.is_finite() || *n < 0.0 || *n > 1.0)
            {
                return None;
            }
            let rgb = if space == "gray" {
                vec![values[0]; 3]
            } else {
                values[..3].to_vec()
            };
            let rgb: Vec<String> = rgb.into_iter().map(js_number).collect();
            let space = if space == "display-p3" {
                "display-p3"
            } else {
                "srgb"
            };
            Some(format!(
                "color({space} {} / {})",
                rgb.join(" "),
                js_number(*values.last()?)
            ))
        })
        .collect();
    if colors.is_empty() || colors.iter().any(Option::is_none) {
        return url.to_string();
    }
    let colors: Vec<String> = colors.into_iter().flatten().collect();
    let gradient = if colors.len() > 1 {
        let stops: String = colors
            .iter()
            .enumerate()
            .map(|(i, color)| {
                format!(
                    r#"<stop offset="{}" stop-color="{color}"/>"#,
                    js_number(i as f64 / (colors.len() - 1) as f64)
                )
            })
            .collect();
        format!(r#"<defs><linearGradient id="bg" x2="0" y2="1">{stops}</linearGradient></defs>"#)
    } else {
        String::new()
    };
    let paint = if colors.len() > 1 {
        "url(#bg)".to_string()
    } else {
        colors[0].clone()
    };
    let markup = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">{gradient}<rect width="128" height="128" rx="28" fill="{paint}"/><image width="128" height="128" href="{url}"/></svg>"#
    );
    data_url(Path::new("icon.svg"), markup.as_bytes())
}

/// The Icon Composer manifest (`icon.json`): layer image names and the fill. `None` when it does
/// not decode.
fn composer(text: &str) -> Option<(Vec<Option<String>>, Option<Fill>)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let mut layers = Vec::new();
    for group in object.get("groups")?.as_array()? {
        for layer in group.as_object()?.get("layers")?.as_array()? {
            let layer = layer.as_object()?;
            layers.push(match layer.get("image-name") {
                None => None,
                Some(name) => Some(name.as_str()?.to_string()),
            });
        }
    }
    let fill = match object.get("fill") {
        None => None,
        Some(fill) => {
            let fill = fill.as_object()?;
            let solid = match fill.get("solid") {
                None => None,
                Some(solid) => Some(solid.as_str()?.to_string()),
            };
            let gradient = match fill.get("linear-gradient") {
                None => None,
                Some(list) => Some(
                    list.as_array()?
                        .iter()
                        .map(|item| item.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()?,
                ),
            };
            Some(Fill { solid, gradient })
        }
    };
    Some((layers, fill))
}

fn relative(root: &Path, file: &Path) -> String {
    oc_git::paths::relative(root, file)
}

/// `discover`: the first usable icon under `directory`, or `None`.
pub fn discover(directory: &Path) -> Option<Icon> {
    let root = oc_util::fs::canonicalize(directory).ok()?;
    let mut children: Vec<String> = std::fs::read_dir(&root)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| !name.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    children.sort_by(|a, b| utf16_cmp(a, b));
    let catalogs = children
        .into_iter()
        .take(128)
        .map(|name| format!("{name}/Assets.xcassets/AppIcon.appiconset"));
    // Prefer flattened icons: a small Composer layer may be only a glow beneath an oversized foreground.
    let names = candidates()
        .into_iter()
        .chain(["AppIcon.icon", "app/AppIcon.icon", "assets/AppIcon.icon"].map(String::from))
        .chain(catalogs)
        .chain(std::iter::once("resources/windows".to_string()));
    for name in names {
        let Ok(candidate) = oc_util::fs::canonicalize(root.join(&name)) else {
            continue;
        };
        if candidate == root || !contains(&root, &candidate) {
            continue;
        }
        if name.ends_with(".icon") {
            let config = read(&root, &candidate.join("icon.json"), &[".json"])
                .and_then(|(_, bytes)| composer(&String::from_utf8_lossy(&bytes)));
            let Some((layers, fill)) = config else {
                continue;
            };
            for layer in layers.into_iter().flatten().filter(|name| !name.is_empty()) {
                let Some((file, bytes)) = read(
                    &root,
                    &candidate.join("Assets").join(&layer),
                    &[".svg", ".png"],
                ) else {
                    continue;
                };
                let plain = data_url(&file, &bytes);
                let url = if file.to_string_lossy().ends_with(".svg") {
                    backdrop(&plain, fill.as_ref())
                } else {
                    plain.clone()
                };
                if url.len() <= MAX_URL {
                    return Some(Icon {
                        path: relative(&root, &file),
                        url,
                    });
                }
                if plain.len() <= MAX_URL {
                    return Some(Icon {
                        path: relative(&root, &file),
                        url: plain,
                    });
                }
            }
            continue;
        }
        let windows = name == "resources/windows";
        let files: Vec<PathBuf> = if name.ends_with(".appiconset") || windows {
            let mut names: Vec<String> = std::fs::read_dir(&candidate)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .filter(|file| {
                            if windows {
                                WINDOWS_ICON.is_match(file)
                            } else {
                                IMAGES.contains(&extname(Path::new(file)).as_str())
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let rank = |file: &str| -> f64 {
                if windows {
                    let size = WINDOWS_ICON
                        .captures(file)
                        .map(|c| js_parse(&c[1]))
                        .unwrap_or(f64::NAN);
                    (size - 128.0).abs()
                } else if file.contains("128") || file.contains("256") {
                    0.0
                } else {
                    1.0
                }
            };
            names.sort_by(|a, b| utf16_cmp(a, b));
            names.sort_by(|a, b| {
                rank(a)
                    .partial_cmp(&rank(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            names
                .into_iter()
                .take(128)
                .map(|file| candidate.join(file))
                .collect()
        } else {
            vec![candidate.clone()]
        };
        for file in files {
            let Some((file, bytes)) = read(&root, &file, IMAGES) else {
                continue;
            };
            let url = data_url(&file, &bytes);
            if url.len() <= MAX_URL {
                return Some(Icon {
                    path: relative(&root, &file),
                    url,
                });
            }
        }
    }
    None
}

/// `refresh`: discover the project's icon and store it when it changed, returning the updated
/// row's `project.updated` payload. The `global` project never gets one.
pub fn refresh(bus: &Bus, id: &str) -> anyhow::Result<Option<Value>> {
    if id == crate::project::GLOBAL {
        return Ok(None);
    }
    let row: Option<(String, Option<String>)> = bus.db().with(|c| {
        c.query_row(
            "SELECT worktree, icon_url FROM project WHERE id = ?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })?;
    let Some((worktree, current)) = row else {
        return Ok(None);
    };
    let Some(image) = discover(Path::new(&worktree)) else {
        return Ok(None);
    };
    if current.as_deref() == Some(image.url.as_str()) {
        return Ok(None);
    }
    bus.db().with(|c| {
        c.query_row(
            "UPDATE project SET icon_url = ? WHERE id = ? RETURNING *",
            rusqlite::params![image.url, id],
            crate::project::project_json,
        )
        .optional()
    })
}

/// `persist` forks this: refresh in the background and publish `project.updated` on a change.
pub fn spawn_refresh(bus: &Bus, id: &str) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let bus = bus.clone();
    let id = id.to_string();
    handle.spawn(async move {
        let published = bus.clone();
        let row = tokio::task::spawn_blocking(move || refresh(&bus, &id)).await;
        if let Ok(Ok(Some(info))) = row {
            published.publish("project.updated", info, None);
        }
    });
}

#[cfg(test)]
mod tests;
