//! Reference sources and aliases.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Serialize;

use crate::schema::{Entry, Reference};

use super::documents;

/// A resolved reference source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ReferenceSource {
    Local {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hidden: Option<bool>,
    },
    Git {
        repository: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hidden: Option<bool>,
    },
}

/// Alias must be non-empty and not contain `/`, whitespace, backtick or comma.
pub fn valid_alias(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c == '/' || c == '`' || c == ',' || c.is_whitespace())
}

/// `references`: per name last replaces; insertion order = first appearance. Local paths: `~/` →
/// home; relative → the declaring document's directory (or the location directory).
pub fn references(
    entries: &[Entry],
    home: &Path,
    location: &Path,
) -> IndexMap<String, ReferenceSource> {
    let mut out = IndexMap::new();
    for (path, info) in documents(entries) {
        let directory = path
            .as_ref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .unwrap_or(location.to_path_buf());
        for (name, entry) in info.references.iter().flatten() {
            if !valid_alias(name) {
                continue;
            }
            let local_path = |value: &str| match value.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None if Path::new(value).has_root() => PathBuf::from(value),
                None => crate::discovery::lexical(&directory.join(value)),
            };
            let source = match entry {
                Reference::Text(s)
                    if s.starts_with('.') || s.starts_with('/') || s.starts_with('~') =>
                {
                    ReferenceSource::Local {
                        path: local_path(s),
                        description: None,
                        hidden: None,
                    }
                }
                Reference::Text(s) => ReferenceSource::Git {
                    repository: s.clone(),
                    branch: None,
                    description: None,
                    hidden: None,
                },
                Reference::Local(l) => ReferenceSource::Local {
                    path: local_path(&l.path),
                    description: l.description.clone(),
                    hidden: l.hidden,
                },
                Reference::Git(g) => ReferenceSource::Git {
                    repository: g.repository.clone(),
                    branch: g.branch.clone(),
                    description: g.description.clone(),
                    hidden: g.hidden,
                },
            };
            out.insert(name.clone(), source);
        }
    }
    out
}
