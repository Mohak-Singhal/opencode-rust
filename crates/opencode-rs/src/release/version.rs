//! Release versions (semver ordering of release tags) and what the running binary was built from.

/// A release version (`parseReleaseVersion`): `[v]MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`, without leading zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

impl Version {
    pub fn parse(input: &str) -> Option<Version> {
        if input.len() > 256 {
            return None;
        }
        let s = input.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let (s, build) = match s.split_once('+') {
            Some((a, b)) => (a, Some(b)),
            None => (s, None),
        };
        if build.is_some_and(|b| !b.split('.').all(identifier)) {
            return None;
        }
        let (core, pre) = match s.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (s, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3
            || parts
                .iter()
                .any(|p| !numeric(p) || (p.len() > 1 && p.starts_with('0')))
        {
            return None;
        }
        let pre: Vec<String> = match pre {
            None => vec![],
            Some(p) => {
                let ids: Vec<&str> = p.split('.').collect();
                if ids
                    .iter()
                    .any(|i| !identifier(i) || (i.len() > 1 && i.starts_with('0') && numeric(i)))
                {
                    return None;
                }
                ids.into_iter().map(String::from).collect()
            }
        };
        Some(Version {
            major: parts[0].parse().ok()?,
            minor: parts[1].parse().ok()?,
            patch: parts[2].parse().ok()?,
            pre,
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Semver precedence: a pre-release sorts before its release; identifiers compare numerically when both are
/// numbers, numbers before words, and a shorter list first.
impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let core =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core != Ordering::Equal {
            return core;
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            _ => {}
        }
        for (a, b) in self.pre.iter().zip(&other.pre) {
            let ord = match (numeric(a), numeric(b)) {
                (true, true) => {
                    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
                    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
                }
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.cmp(b),
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.pre.len().cmp(&other.pre.len())
    }
}

/// What this binary is.
#[derive(Clone, Debug, PartialEq)]
pub enum Installed {
    /// Built from a release tag (`0.2.0+abc1234`), possibly with commits after it (`0.2.0+3.abc1234`, which
    /// counts as 0.2.0).
    Release { version: Version, build: String },
    /// Built without a release tag (`20261027.124153+abc1234`), or without any build version.
    Local { build: Option<String> },
}

impl Installed {
    pub fn from_build(build: Option<&str>) -> Installed {
        let Some(build) = build.filter(|b| !b.is_empty()) else {
            return Installed::Local { build: None };
        };
        let release = build.split('+').next().unwrap_or_default();
        match Version::parse(release) {
            Some(version) => Installed::Release {
                version,
                build: build.to_string(),
            },
            None => Installed::Local {
                build: Some(build.to_string()),
            },
        }
    }

    /// The build as `opencode-rs --version` shows it.
    pub fn build(&self) -> Option<&str> {
        match self {
            Installed::Release { build, .. } => Some(build),
            Installed::Local { build } => build.as_deref(),
        }
    }
}
