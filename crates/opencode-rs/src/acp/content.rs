//! Prompt content (`acp/content.ts`, `acp/prompt.ts`): turning ACP content blocks into the
//! server's prompt parts.

use base64::Engine;
use serde_json::{Value, json};

use super::AcpError;
use super::protocol::{Catalog, R, s};

fn filename_from_uri(uri: &str) -> Option<String> {
    if uri.is_empty() || uri.starts_with("data:") {
        return None;
    }
    let base = |p: &str| {
        p.rsplit('/')
            .next()
            .filter(|b| !b.is_empty())
            .map(String::from)
    };
    match url::Url::parse(uri) {
        Ok(u) => {
            if let Some((_, p)) = u.query_pairs().find(|(k, _)| k == "path") {
                return base(&p);
            }
            base(&percent_encoding::percent_decode_str(u.path()).decode_utf8_lossy())
        }
        Err(_) => base(uri),
    }
}

/// Converted ACP prompt part: `(text, synthetic, ignored)` or a file `(url, filename, mime)`.
#[derive(Debug, Clone)]
pub(super) enum Part {
    Text {
        text: String,
        synthetic: bool,
        ignored: bool,
    },
    File {
        url: String,
        filename: String,
        #[allow(dead_code)]
        // reason: carried with the part for parity; only `url` and `filename` are read
        mime: String,
    },
}

fn resource_link_to_part(uri: &str, name: Option<&str>, mime: Option<&str>) -> Part {
    let mime = mime.unwrap_or("text/plain").to_string();
    if uri.starts_with("file://") {
        let filename = name
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| filename_from_uri(uri))
            .unwrap_or_else(|| "file".into());
        return Part::File {
            url: uri.into(),
            filename,
            mime,
        };
    }
    if uri.starts_with("zed://")
        && let Ok(u) = url::Url::parse(uri)
        && let Some((_, path)) = u.query_pairs().find(|(k, _)| k == "path")
    {
        let file_url = url::Url::from_file_path(path.as_ref())
            .map(|u| u.to_string())
            .unwrap_or_else(|_| format!("file://{path}"));
        let filename = name
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| path.rsplit('/').next().map(String::from))
            .unwrap_or_else(|| "file".into());
        return Part::File {
            url: file_url,
            filename,
            mime,
        };
    }
    Part::Text {
        text: match name {
            Some(n) if !n.is_empty() => format!("[{n}]({uri})"),
            _ => uri.to_string(),
        },
        synthetic: false,
        ignored: false,
    }
}

fn prompt_parts(blocks: &[Value]) -> Vec<Part> {
    let mut parts = vec![];
    for b in blocks {
        match s(b, "type") {
            "text" => {
                let audience: Vec<&str> = b
                    .pointer("/annotations/audience")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                parts.push(Part::Text {
                    text: s(b, "text").into(),
                    synthetic: audience == ["assistant"],
                    ignored: audience == ["user"],
                });
            }
            "image" => {
                let data = s(b, "data");
                let uri = s(b, "uri");
                let mime = s(b, "mimeType");
                let url = if !data.is_empty() {
                    format!("data:{mime};base64,{data}")
                } else {
                    uri.to_string()
                };
                if url.is_empty() {
                    continue;
                }
                let filename = filename_from_uri(uri).unwrap_or_else(|| "image".into());
                if url.starts_with("data:") {
                    parts.push(Part::File {
                        url,
                        filename,
                        mime: mime.into(),
                    });
                } else {
                    parts.push(resource_link_to_part(&url, Some(&filename), Some(mime)));
                }
            }
            "resource_link" => parts.push(resource_link_to_part(
                s(b, "uri"),
                b.get("name").and_then(Value::as_str),
                b.get("mimeType").and_then(Value::as_str),
            )),
            "resource" => {
                let r = b.get("resource").cloned().unwrap_or(Value::Null);
                let uri = s(&r, "uri");
                if let Some(text) = r.get("text").and_then(Value::as_str) {
                    let label = match url::Url::parse(uri) {
                        Ok(u) if u.scheme() == "file" => {
                            let path = u
                                .to_file_path()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|_| {
                                    percent_encoding::percent_decode_str(u.path())
                                        .decode_utf8_lossy()
                                        .into_owned()
                                });
                            let line =
                                u.fragment()
                                    .and_then(|f| f.strip_prefix('L'))
                                    .and_then(|l| {
                                        let digits: String =
                                            l.chars().take_while(char::is_ascii_digit).collect();
                                        (!digits.is_empty()).then_some(digits)
                                    });
                            format!(
                                "{path}{}",
                                line.map(|l| format!(":{l}")).unwrap_or_default()
                            )
                        }
                        _ => uri.to_string(),
                    };
                    parts.push(Part::Text {
                        text: format!("[{label}]\n{text}"),
                        synthetic: false,
                        ignored: false,
                    });
                } else if let (Some(blob), Some(mime)) = (
                    r.get("blob").and_then(Value::as_str),
                    r.get("mimeType").and_then(Value::as_str),
                ) {
                    let url = if uri.starts_with("data:") {
                        uri.to_string()
                    } else {
                        format!("data:{mime};base64,{blob}")
                    };
                    parts.push(Part::File {
                        url,
                        filename: filename_from_uri(uri).unwrap_or_else(|| "file".into()),
                        mime: mime.into(),
                    });
                }
            }
            _ => {}
        }
    }
    parts
}

pub(super) struct Prepared {
    pub(super) text: String,
    pub(super) files: Vec<Value>,
    pub(super) synthetic: Vec<String>,
    pub(super) slash: Option<(String, String)>,
    pub(super) start_compaction: bool,
    pub(super) start_id: String,
    pub(super) command: Option<Value>,
}

pub(super) fn prepare(catalog: &Catalog, blocks: &[Value]) -> R<Prepared> {
    if blocks
        .iter()
        .any(|b| s(b, "type") == "image" && s(b, "data").is_empty() && s(b, "uri").is_empty())
    {
        return Err(AcpError::invalid_request(
            "image content has no data or uri",
            Some("prompt"),
        ));
    }
    let mut parts = prompt_parts(blocks);
    for p in parts.iter_mut() {
        if let Part::File { url, filename, .. } = p
            && url.starts_with("file://")
        {
            let path = url::Url::parse(url)
                .ok()
                .and_then(|u| u.to_file_path().ok());
            let readable = path
                .as_ref()
                .is_some_and(|p| p.is_dir() || std::fs::File::open(p).is_ok());
            if !readable {
                *p = Part::Text {
                    text: format!("[{filename}]({url})"),
                    synthetic: false,
                    ignored: false,
                };
            }
        }
    }
    let visible: Vec<&Part> = parts
        .iter()
        .filter(|p| {
            !matches!(
                p,
                Part::Text {
                    synthetic: true,
                    ..
                } | Part::Text { ignored: true, .. }
            )
        })
        .collect();
    let text = visible
        .iter()
        .filter_map(|p| {
            if let Part::Text { text, .. } = p {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let files = visible
        .iter()
        .filter_map(|p| {
            if let Part::File { url, filename, .. } = p {
                Some(json!({"uri": url, "name": filename}))
            } else {
                None
            }
        })
        .collect();
    let synthetic = parts
        .iter()
        .filter_map(|p| {
            if let Part::Text {
                text,
                synthetic: true,
                ..
            } = p
            {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect();
    let trimmed = text.trim();
    let slash = trimmed.strip_prefix('/').and_then(|rest| {
        let mut tokens = rest.split_whitespace();
        let name = tokens.next()?.to_string();
        Some((
            name,
            tokens.collect::<Vec<_>>().join(" ").trim().to_string(),
        ))
    });
    let start_compaction = slash.as_ref().is_some_and(|(n, _)| n == "compact");
    let command = slash
        .as_ref()
        .and_then(|(n, _)| catalog.commands.iter().find(|c| s(c, "name") == n).cloned());
    Ok(Prepared {
        text,
        files,
        synthetic,
        slash,
        start_compaction,
        start_id: oc_schema::id::message(),
        command,
    })
}

/// `partsToContentChunks` for replayed user files.
pub(super) fn file_chunk(url: &str, filename: Option<&str>, mime: &str) -> Option<Value> {
    if url.starts_with("file://") {
        return Some(
            json!({"type": "resource_link", "uri": url, "name": filename.unwrap_or("file"), "mimeType": mime}),
        );
    }
    let re = regex::Regex::new(r"^data:([^;]+);base64,(.*)$").expect("constant regex");
    let c = re.captures(url)?;
    let (m, data) = (c.get(1)?.as_str(), c.get(2)?.as_str());
    let file_url = |n: &str| {
        url::Url::from_file_path(std::env::current_dir().unwrap_or_default().join(n))
            .map(|u| u.to_string())
            .unwrap_or_default()
    };
    if m.starts_with("image/") {
        return Some(
            json!({"type": "image", "mimeType": m, "data": data, "uri": file_url(filename.unwrap_or("image"))}),
        );
    }
    if m.starts_with("text/") || m == "application/json" {
        let text = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        return Some(
            json!({"type": "resource", "resource": {"uri": file_url(filename.unwrap_or("file")), "mimeType": m, "text": text}}),
        );
    }
    Some(
        json!({"type": "resource", "resource": {"uri": file_url(filename.unwrap_or("file")), "mimeType": m, "blob": data}}),
    )
}
