//! Package spec parsing: targets, validity checks and cache keys.

use super::*;

/// A parsed package spec (the subset of npm-package-arg upstream accepts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Registry {
        name: String,
        spec: String,
        mutable: bool,
    },
    Git {
        name: Option<String>,
        slug: String,
        mutable: bool,
    },
}

fn valid_name(name: &str) -> bool {
    let check = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && !part.starts_with('_')
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-._~".contains(c))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, pkg)| check(scope) && check(pkg) && !pkg.contains('/')),
        None => name.len() <= 214 && check(name) && !name.contains('/'),
    }
}

pub(super) fn is_hex_commit(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn is_git(spec: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "git+",
        "git://",
        "github:",
        "gitlab:",
        "bitbucket:",
        "gist:",
        "git@",
        "ssh://git@",
    ];
    if PREFIXES.iter().any(|p| spec.starts_with(p)) {
        return true;
    }
    let base = spec.split('#').next().unwrap_or(spec);
    if (base.starts_with("https://") || base.starts_with("http://")) && base.ends_with(".git") {
        return true;
    }
    // GitHub shorthand `user/repo[#ref]`.
    !spec.starts_with('@')
        && !spec.starts_with('.')
        && !spec.starts_with('/')
        && !base.contains(':')
        && base.split('/').count() == 2
        && base.split('/').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        })
}

fn git_slug(spec: &str) -> String {
    let base = spec.split('#').next().unwrap_or(spec);
    let decoded = percent_decode(base).unwrap_or_else(|| base.to_string());
    let trimmed = decoded
        .strip_suffix(".git")
        .or_else(|| decoded.strip_suffix(".GIT"))
        .unwrap_or(&decoded)
        .to_string();
    let last = trimmed.rsplit(['/', ':', '\\']).next().unwrap_or("");
    let mut out = String::new();
    let mut dash = false;
    for c in last.chars() {
        if c.is_ascii_alphanumeric() || "._-".contains(c) {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "repository".into()
    } else {
        out
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_exact_version(spec: &str) -> bool {
    let core = spec
        .strip_prefix('v')
        .unwrap_or(spec)
        .strip_prefix('=')
        .unwrap_or(spec);
    let main = core.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = main.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// `parse` in npm.ts.
pub fn parse(pkg: &str) -> Option<Target> {
    let pkg = pkg.trim();
    if pkg.is_empty() {
        return None;
    }
    // `name@git-url` keeps the name.
    let (named, rest) = match pkg.strip_prefix('@') {
        Some(scoped) => match scoped.find('@') {
            Some(i) => (Some(&pkg[..i + 1]), Some(&pkg[i + 2..])),
            None => (Some(pkg), None),
        },
        None => match pkg.find('@') {
            Some(0) | None => (Some(pkg), None),
            Some(i) if pkg[..i].contains(['/', ':']) => (None, None),
            Some(i) => (Some(&pkg[..i]), Some(&pkg[i + 1..])),
        },
    };
    if let (Some(name), Some(rest)) = (named, rest)
        && valid_name(name)
    {
        if is_git(rest) && rest.contains(['/', ':']) {
            let committish = rest.split_once('#').map(|(_, c)| c).unwrap_or("");
            return Some(Target::Git {
                name: Some(name.into()),
                slug: git_slug(pkg),
                mutable: !is_hex_commit(committish),
            });
        }
        if rest.is_empty()
            || rest.starts_with("npm:")
            || rest.starts_with("file:")
            || rest.contains("://")
            || rest.starts_with('.')
            || rest.starts_with('/')
        {
            return None;
        }
        return Some(Target::Registry {
            name: name.into(),
            spec: rest.into(),
            mutable: !is_exact_version(rest),
        });
    }
    if is_git(pkg) {
        let committish = pkg.split_once('#').map(|(_, c)| c).unwrap_or("");
        return Some(Target::Git {
            name: None,
            slug: git_slug(pkg),
            mutable: !is_hex_commit(committish),
        });
    }
    if named == Some(pkg) && valid_name(pkg) {
        return Some(Target::Registry {
            name: pkg.into(),
            spec: "latest".into(),
            mutable: true,
        });
    }
    None
}

/// Upstream's install target check (`"Plugin target must be an npm registry package or Git package specifier"`).
pub fn is_installable(pkg: &str) -> bool {
    parse(pkg).is_some()
}

pub fn sanitize(pkg: &str) -> String {
    if !cfg!(windows) {
        return pkg.to_string();
    }
    pkg.chars()
        .map(|c| {
            if "<>:\"|?*".contains(c) || (c as u32) < 32 {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// `Npm.installs(pkg)`: what `pkg` installs — a registry package's name
/// (an alias resolves to the real package's), a local source's absolute path,
/// or a Git/URL source as npm records it, which no package name or path
/// matches. `None` when npm can't parse it (2.5.1 #69172).
pub fn installs(pkg: &str) -> Option<String> {
    let pkg = pkg.trim();
    if pkg.is_empty() {
        return None;
    }
    // A local path is what npm installs, resolved so the policy check and the
    // load see the same directory.
    if Path::new(pkg).is_absolute() {
        return Some(pkg.to_string());
    }
    match parse(pkg) {
        Some(Target::Registry { name, .. }) => Some(name),
        Some(Target::Git { .. }) => {
            // npm records a Git source with its scheme; keep the spec as written.
            Some(pkg.to_string())
        }
        None => None,
    }
}

/// `cacheKey`.
pub fn cache_key(pkg: &str) -> String {
    match parse(pkg) {
        Some(Target::Git { slug, .. }) => format!(
            "git-{slug}-{}",
            &hex::encode(Sha256::digest(pkg.as_bytes()))[..12]
        ),
        Some(Target::Registry { name, spec, .. }) => sanitize(&format!("{name}@{spec}")),
        None => sanitize(pkg),
    }
}
