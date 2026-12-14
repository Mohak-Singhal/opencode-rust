//! Autocomplete options for agents, references, files, and slash commands, and the prompt layout.

use super::{
    Composer, Host, MenuMode, OptionKind, PromptLayout, PromptOption, file_url,
    footer_prompt_layout,
};
use crate::mini::fuzzysort;
use crate::mini::menu::{FOOTER_COMPACT_WIDTH, MenuItem};
use crate::mini::prompt_shared::EXIT_COMMANDS;
use crate::mini::types::{MentionRange, PromptPart};
use crate::mini::util::{parse_file_line_range, strip_file_line_range};
use crate::util::locale;

impl Composer {
    /// Menu width for display trimming (`width()` in createPromptState).
    fn menu_width(term_width: usize) -> usize {
        term_width.saturating_sub(if term_width < FOOTER_COMPACT_WIDTH {
            2
        } else {
            4
        })
    }

    fn agent_options(&self, host: &dyn Host) -> Vec<PromptOption> {
        host.agents()
            .iter()
            .filter(|a| !a.hidden && a.mode != "primary")
            .map(|a| PromptOption {
                item: MenuItem {
                    display: format!("@{}", a.name),
                    ..Default::default()
                },
                kind: OptionKind::Mention {
                    value: a.id.clone(),
                    part: PromptPart::Agent {
                        name: a.id.clone(),
                        source: Some(MentionRange::default()),
                    },
                    directory: false,
                },
            })
            .collect()
    }

    fn reference_options(&self, host: &dyn Host) -> Vec<PromptOption> {
        host.references()
            .iter()
            .map(|r| PromptOption {
                item: MenuItem {
                    display: format!("@{}", r.name),
                    description: Some(
                        r.description
                            .clone()
                            .unwrap_or_else(|| r.source_detail.clone()),
                    ),
                    ..Default::default()
                },
                kind: OptionKind::Mention {
                    value: r.name.clone(),
                    part: PromptPart::File {
                        url: file_url(&r.path),
                        filename: Some(r.name.clone()),
                        mime: Some("application/x-directory".into()),
                        description: None,
                        source: Some((r.name.clone(), MentionRange::default())),
                    },
                    directory: false,
                },
            })
            .collect()
    }

    fn file_options(&self, host: &dyn Host, term_width: usize) -> Vec<PromptOption> {
        let (_, range) = parse_file_line_range(&self.query);
        let width = Self::menu_width(term_width);
        let dir = host.directory();
        self.files
            .iter()
            .map(|item| {
                let directory = item.ends_with('/');
                let mut filename = item.clone();
                let mut url = file_url(&super::super::util::resolve(&dir, item));
                if let Some((start, end)) = range
                    && !directory
                {
                    filename = format!(
                        "{item}#{start}{}",
                        end.map(|e| format!("-{e}")).unwrap_or_default()
                    );
                    url = format!(
                        "{url}?start={start}{}",
                        end.map(|e| format!("&end={e}")).unwrap_or_default()
                    );
                }
                let parts: Vec<&str> = filename.split('/').collect();
                let take = if directory {
                    parts.len().saturating_sub(1)
                } else {
                    parts.len()
                };
                let paths: Vec<String> = (0..take)
                    .map(|i| format!("@{}", parts[i..].join("/")))
                    .collect();
                let display = paths
                    .iter()
                    .find(|p| locale::width(p) <= width)
                    .cloned()
                    .or_else(|| paths.last().cloned())
                    .unwrap_or(format!("@{filename}"));
                PromptOption {
                    item: MenuItem {
                        display,
                        ..Default::default()
                    },
                    kind: OptionKind::Mention {
                        value: filename.clone(),
                        part: PromptPart::File {
                            url,
                            filename: Some(filename.clone()),
                            mime: Some(
                                if directory {
                                    "application/x-directory"
                                } else {
                                    "text/plain"
                                }
                                .into(),
                            ),
                            description: None,
                            source: Some((item.clone(), MentionRange::default())),
                        },
                        directory,
                    },
                }
            })
            .collect()
    }

    fn slash_options(&self, host: &dyn Host) -> Vec<PromptOption> {
        let slash = |name: &str, action: Option<&'static str>, description: &str| PromptOption {
            item: MenuItem {
                display: format!("/{name}"),
                description: Some(description.into()),
                ..Default::default()
            },
            kind: OptionKind::Slash {
                name: name.into(),
                action,
            },
        };
        let mut builtins = vec![
            slash("editor", Some("editor"), "compose in your external editor"),
            slash(
                "settings",
                Some("settings"),
                "configure Mini transcript output",
            ),
            slash("new", None, "start a new session"),
            slash(
                "compact",
                None,
                "compact older session context to free space",
            ),
        ];
        for name in EXIT_COMMANDS {
            builtins.push(slash(name, None, "close OpenCode"));
        }
        let hidden: Vec<String> = builtins
            .iter()
            .map(|b| match &b.kind {
                OptionKind::Slash { name, .. } => name.clone(),
                _ => String::new(),
            })
            .collect();
        let mut all: Vec<PromptOption> = host
            .commands()
            .unwrap_or(&[])
            .iter()
            .filter(|c| !hidden.contains(&c.name))
            .map(|c| PromptOption {
                item: MenuItem {
                    display: format!(
                        "/{}{}",
                        c.name,
                        if c.source.as_deref() == Some("mcp") {
                            ":mcp"
                        } else {
                            ""
                        }
                    ),
                    description: c.description.clone(),
                    ..Default::default()
                },
                kind: OptionKind::Slash {
                    name: c.name.clone(),
                    action: None,
                },
            })
            .collect();
        all.extend(builtins);
        all.sort_by(|a, b| locale::compare(&a.item.display, &b.item.display));
        all
    }

    /// `options()`.
    pub fn options(&self, host: &dyn Host, term_width: usize) -> Vec<PromptOption> {
        let mixed = if self.mode == MenuMode::Slash {
            self.slash_options(host)
        } else {
            let mut v = self.agent_options(host);
            v.extend(self.file_options(host, term_width));
            v.extend(self.reference_options(host));
            v
        };
        if self.query.is_empty() {
            return mixed;
        }
        let next = strip_file_line_range(&self.query);
        let keys = |o: &PromptOption| -> Vec<Option<String>> {
            let value = match &o.kind {
                OptionKind::Mention { value, .. } => value.clone(),
                OptionKind::Slash { name, .. } => name.clone(),
            };
            vec![
                Some(value),
                Some(o.item.display.clone()),
                o.item.description.clone(),
            ]
        };
        if self.mode == MenuMode::Mention {
            let agents = self.agent_options(host);
            let refs = self.reference_options(host);
            let mut out: Vec<PromptOption> = fuzzysort::go(&next, &agents, keys)
                .into_iter()
                .map(|i| agents[i].clone())
                .collect();
            out.extend(self.file_options(host, term_width));
            out.extend(
                fuzzysort::go(&next, &refs, keys)
                    .into_iter()
                    .map(|i| refs[i].clone()),
            );
            return out;
        }
        let slash_keys = |o: &PromptOption| -> Vec<Option<String>> {
            let value = match &o.kind {
                OptionKind::Mention { value, .. } => value.trim_end().to_string(),
                OptionKind::Slash { name, .. } => name.trim_end().to_string(),
            };
            vec![
                Some(value),
                Some(o.item.display.clone()),
                o.item.description.clone(),
            ]
        };
        fuzzysort::go(&next, &mixed, slash_keys)
            .into_iter()
            .map(|i| mixed[i].clone())
            .collect()
    }

    /// `layout()`.
    pub fn layout(&self, host: &dyn Host, term_width: usize) -> PromptLayout {
        let options = if self.visible() {
            self.options(host, term_width).len().max(1)
        } else {
            0
        };
        let images = self.image_preview && !host.mono() && !self.shell && !self.images().is_empty();
        footer_prompt_layout(
            host.term_height(),
            self.lines,
            options,
            self.status_rows,
            images,
        )
    }

    /// `images()`: the draft's inline images (`deduplicatePromptImages(attachments())` filtered to `data:image/`).
    pub fn images(&self) -> Vec<String> {
        let mut seen: std::collections::HashMap<String, std::collections::HashSet<String>> =
            std::collections::HashMap::new();
        let files: Vec<&PromptPart> = self
            .parts
            .iter()
            .filter(|p| matches!(p, PromptPart::File { .. }))
            .collect();
        let dedupe = files.len() >= 2;
        files
            .into_iter()
            .filter_map(|p| match p {
                PromptPart::File {
                    url,
                    filename,
                    description,
                    source,
                    ..
                } => {
                    let mention = source.as_ref().map(|(_, m)| m.value.as_str()).unwrap_or("");
                    if dedupe && url.starts_with("data:image/") && !mention.is_empty() {
                        let meta = serde_json::to_string(&(filename, description, mention))
                            .unwrap_or_default();
                        if !seen.entry(meta).or_default().insert(url.clone()) {
                            return None;
                        }
                    }
                    url.starts_with("data:image/").then(|| url.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn menu_limit(&self, host: &dyn Host, term_width: usize) -> usize {
        self.layout(host, term_width).menu.max(1)
    }
}
