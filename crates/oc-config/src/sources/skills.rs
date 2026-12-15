//! Skill file parsing/scanning (`config/plugin/skill.ts`, `skill-file.ts`,
//! `compatibility.ts`; extracted from `sources.rs`, re-exported at `sources::`).

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::markdown;
use crate::schema::Entry;

/// Prefix text for commands run as subagents.
pub const SUBAGENT_PREFIX: &str = "You are a subagent spawned by another session.";

// ---------------------------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------------------------

/// Parsed skill file (`Skill.Info`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autoinvoke: Option<bool>,
    pub path: PathBuf,
    pub content: String,
    /// The other files of an in-memory (`skill://`) skill by path from its root, sorted, without `SKILL.md`
    /// (`Skill.files`). Only the Console plugin attaches them; they are not part of `Skill.Info`.
    #[serde(skip)]
    pub files: Vec<(String, String)>,
}

/// Why a skill file was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSkip {
    Markdown,
    Frontmatter,
}

fn boolean_value(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_f64() {
            Some(1.0) => Some(true),
            Some(0.0) => Some(false),
            _ => None,
        },
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// `SkillFile.parse(directory, filepath, content)`.
pub fn parse_skill(directory: &Path, file: &Path, content: &str) -> Result<Skill, SkillSkip> {
    let markdown = markdown::parse_option(content).ok_or(SkillSkip::Markdown)?;
    let fm = &markdown.data;
    let string_field = |key: &str| -> Result<Option<String>, SkillSkip> {
        match fm.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(SkillSkip::Frontmatter),
        }
    };
    let name = string_field("name")?;
    let description = string_field("description")?;
    let basename = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = file.parent().unwrap_or(Path::new("/"));
    let id = if parent == directory && basename != "SKILL.md" {
        basename
            .strip_suffix(".md")
            .unwrap_or(&basename)
            .to_string()
    } else {
        parent
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    let metadata = fm.get("metadata").and_then(Value::as_object);
    let autoinvoke = metadata
        .and_then(|m| boolean_value(m.get("opencode/autoinvoke")))
        .or_else(|| {
            (boolean_value(fm.get("disable-model-invocation")) == Some(true)).then_some(false)
        });
    Ok(Skill {
        name: name.unwrap_or_else(|| id.clone()),
        id,
        description,
        autoinvoke,
        path: file.to_path_buf(),
        content: markdown.content,
        files: Vec::new(),
    })
}

/// Maximum directory depth of the skill scan (`SkillScan`).
const SKILL_SCAN_MAX_DEPTH: usize = 6;

/// `SkillScan.scan`: a breadth-first scan to depth 6 that stops descending at a directory holding a
/// `SKILL.md` (that file is the directory's skill). Top-level `*.md` files are skills too. Dot
/// directories and files, `node_modules`, `.git`, `.venv`, `venv` and `__pycache__` are skipped.
/// Symlinks are followed. Sorted.
pub fn scan_skill_files(directory: &Path) -> Vec<PathBuf> {
    #[derive(PartialEq)]
    enum Kind {
        Directory,
        File,
        Other,
    }
    let mut files = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        std::collections::VecDeque::from([(directory.to_path_buf(), 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let children: Vec<(String, PathBuf, Kind)> = read
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.')
                    || crate::discovery::IGNORED_DIRECTORIES.contains(&name.as_str())
                {
                    return None;
                }
                let path = entry.path();
                let kind = match entry.file_type() {
                    Ok(t) if t.is_symlink() => match std::fs::metadata(&path) {
                        Ok(m) if m.is_dir() => Kind::Directory,
                        Ok(m) if m.is_file() => Kind::File,
                        _ => Kind::Other,
                    },
                    Ok(t) if t.is_dir() => Kind::Directory,
                    Ok(t) if t.is_file() => Kind::File,
                    _ => Kind::Other,
                };
                Some((name, path, kind))
            })
            .collect();
        if let Some((_, skill, _)) = children
            .iter()
            .find(|(name, _, kind)| *kind == Kind::File && name == "SKILL.md")
        {
            files.push(skill.clone());
            continue;
        }
        if depth == 0 {
            files.extend(
                children
                    .iter()
                    .filter(|(name, _, kind)| *kind == Kind::File && name.ends_with(".md"))
                    .map(|(_, p, _)| p.clone()),
            );
        }
        if depth < SKILL_SCAN_MAX_DEPTH {
            queue.extend(
                children
                    .into_iter()
                    .filter(|(_, _, kind)| *kind == Kind::Directory)
                    .map(|(_, p, _)| (p, depth + 1)),
            );
        }
    }
    files.sort();
    files
}

/// Parse every skill in a directory (later ids replace earlier ones, keeping first position).
pub fn scan_skills(directory: &Path) -> Vec<Skill> {
    let mut out: IndexMap<String, Skill> = IndexMap::new();
    for file in scan_skill_files(directory) {
        let Ok(Some(content)) = crate::load::read_safe(&file) else {
            continue;
        };
        if content.is_empty() {
            continue;
        }
        match parse_skill(directory, &file, &content) {
            Ok(skill) => {
                out.insert(skill.id.clone(), skill);
            }
            Err(reason) => {
                tracing::debug!(filepath = %file.display(), reason = ?reason, "skill file skipped")
            }
        }
    }
    out.into_values().collect()
}

/// A skill source (`Skill.DirectorySource | Skill.UrlSource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SkillSource {
    Directory { path: PathBuf },
    Url { url: String },
}

/// Skill sources: `<dir>/skill`, `<dir>/skills` per Directory, then configured items
/// (`http(s)` URL, `~/` → home, absolute, else joined to the location directory); deduplicated.
pub fn skill_sources(entries: &[Entry], home: &Path, location: &Path) -> Vec<SkillSource> {
    let mut out: Vec<SkillSource> = Vec::new();
    let mut add = |s: SkillSource| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for dir in entries.iter().filter_map(Entry::directory) {
        add(SkillSource::Directory {
            path: dir.join("skill"),
        });
        add(SkillSource::Directory {
            path: dir.join("skills"),
        });
    }
    for item in entries
        .iter()
        .filter_map(Entry::info)
        .flat_map(|i| i.skills.iter().flatten())
    {
        if let Ok(url) = url::Url::parse(item)
            && (url.scheme() == "http" || url.scheme() == "https")
        {
            add(SkillSource::Url { url: item.clone() });
            continue;
        }
        let expanded = match item.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(item),
        };
        let path = if expanded.is_absolute() {
            expanded
        } else {
            crate::discovery::lexical(&location.join(expanded))
        };
        add(SkillSource::Directory { path });
    }
    out
}

/// Skills from compatibility roots (`<root>/skills`, realpath-resolved; later ids win).
pub fn compatibility_skills(claude: &[PathBuf], agents: &[PathBuf]) -> Vec<Skill> {
    let mut out: IndexMap<String, Skill> = IndexMap::new();
    for root in claude.iter().chain(agents) {
        let Ok(resolved) = oc_util::fs::canonicalize(root.join("skills")) else {
            continue;
        };
        for skill in scan_skills(&resolved) {
            out.insert(skill.id.clone(), skill);
        }
    }
    out.into_values().collect()
}
