//! Bracketed-paste handling, including pasted file paths.

use crate::app::App;
use crate::ui::dialog;
use crate::ui::prompt::ChipKind;
use serde_json::json;

impl App {
    pub fn paste(&mut self, text: &str) {
        self.dirty = true;
        if let Some(d) = self.dialogs.last_mut() {
            dialog::paste(d, text);
            return;
        }
        if let Some(f) = self.form_ui.as_mut()
            && f.editing
        {
            f.text.push_str(text);
            return;
        }
        if !self.prompt_active() {
            return;
        }
        let normalized = crate::util::locale::strip_ansi(text)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if self.paste_files(&normalized) {
            return;
        }
        let compact = self.config.prompt_paste() != "full";
        self.editor.paste(&normalized, compact);
        self.after_edit();
    }

    /// File-path paste: images/PDF become attachment chips, SVG becomes a pasted-text chip.
    fn paste_files(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return false;
        }
        let candidates: Vec<String> = {
            let single = trimmed.trim_matches(|c| c == '\'' || c == '"').to_string();
            let single = single
                .strip_prefix("file://")
                .map(|s| s.to_string())
                .unwrap_or(single)
                .replace("\\ ", " ");
            if std::path::Path::new(&single).is_file() {
                vec![single]
            } else {
                let parts: Vec<String> = trimmed
                    .split_whitespace()
                    .map(|s| s.trim_matches(|c| c == '\'' || c == '"').to_string())
                    .collect();
                if parts.len() <= 32 && parts.iter().all(|p| std::path::Path::new(p).is_file()) {
                    parts
                } else {
                    vec![]
                }
            }
        };
        if candidates.is_empty() {
            return false;
        }
        let mut total = 0u64;
        let mut items = Vec::new();
        for p in &candidates {
            let ext = p.rsplit('.').next().unwrap_or("").to_lowercase();
            let mime = match ext.as_str() {
                "avif" => "image/avif",
                "gif" => "image/gif",
                "jpeg" | "jpg" => "image/jpeg",
                "png" => "image/png",
                "webp" => "image/webp",
                "pdf" => "application/pdf",
                "svg" => "image/svg+xml",
                _ => return false,
            };
            let Ok(bytes) = std::fs::read(p) else {
                return false;
            };
            total += bytes.len() as u64;
            if total > 20 * 1024 * 1024 {
                return false;
            }
            items.push((p.clone(), mime, bytes));
        }
        use base64::Engine;
        for (p, mime, bytes) in items {
            let name = p.rsplit('/').next().unwrap_or(&p).to_string();
            if mime == "image/svg+xml" {
                let label = format!("[SVG: {name}]");
                self.editor.insert_chip(
                    &label,
                    ChipKind::Paste,
                    json!({ "text": String::from_utf8_lossy(&bytes) }),
                    true,
                );
                continue;
            }
            let kind = if mime == "application/pdf" {
                "PDF"
            } else {
                "Image"
            };
            let label = self.editor.next_attachment_label(kind);
            let uri = format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            );
            // `path` is the local file the attachment was read from; it stays in the TUI.
            let path = crate::util::paths::resolve(&p);
            self.editor.insert_chip(
                &label,
                ChipKind::Paste,
                json!({ "uri": uri, "name": name, "mime": mime, "path": path }),
                true,
            );
        }
        true
    }
}
