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
    #[cfg_attr(not(all(test, feature = "upstream-fixtures")), allow(dead_code))]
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

/// The application release version of this port (`2.6.3-rs.1`): the upstream
/// OpenCode compatibility version plus this port's own release counter.
///
/// Compatibility (`2.6.3`) and application (`-rs.1`) versions are compared
/// separately: ordering is compatibility core first, then the `rs` counter,
/// then any remaining prerelease identifiers — so `2.6.3-rs.1 < 2.6.3-rs.2`
/// and a plain `2.6.3` (counter 0) never compares above `2.6.3-rs.1`.
/// Stable-channel tags look like `v2.6.3-rs.1`; prereleases append further
/// identifiers (`v2.6.3-rs.1-beta.1`).
#[allow(dead_code)]
pub const APP_VERSION: &str = "2.6.7-rs.2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppVersion {
    /// Compatibility version with the `rs.<n>` pair removed.
    pub compat: Version,
    /// The port's release counter (`rs.<n>`); 0 when the tag had no suffix.
    pub rs: u64,
}

impl AppVersion {
    /// Parse an application release version such as:
    /// - `2.6.3-rs.1` / `v2.6.3-rs.1`
    /// - `2.6.3-rs.3-beta.1` / `v2.6.3-rs.3-beta.1`
    /// - `2.6.3-rs.3.rc.1`
    /// - `0.2.0` (compatibility-only tag, `rs = 0`)
    /// - `2.6.3-rs.1+abc1234` (build metadata ignored for ordering)
    pub fn parse(input: &str) -> Option<AppVersion> {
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
        let (core, pre_raw) = match s.split_once('-') {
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
        let major: u64 = parts[0].parse().ok()?;
        let minor: u64 = parts[1].parse().ok()?;
        let patch: u64 = parts[2].parse().ok()?;

        let (rs, pre) = match pre_raw {
            None => (0u64, Vec::new()),
            Some(p) => {
                if let Some(after_rs) = p.strip_prefix("rs.") {
                    // Find where the numeric `<n>` ends: end of string, '-', or '.'.
                    let digits_len = after_rs.bytes().take_while(|b| b.is_ascii_digit()).count();
                    if digits_len == 0 {
                        return None;
                    }
                    let num_str = &after_rs[..digits_len];
                    if num_str.len() > 1 && num_str.starts_with('0') {
                        return None;
                    }
                    let rs: u64 = num_str.parse().ok()?;
                    let rest = &after_rs[digits_len..];
                    if rest.is_empty() {
                        (rs, Vec::new())
                    } else {
                        let tail = rest.strip_prefix('-').or_else(|| rest.strip_prefix('.'))?;
                        let ids: Vec<&str> = tail.split('.').collect();
                        if ids.iter().any(|i| {
                            !identifier(i) || (i.len() > 1 && i.starts_with('0') && numeric(i))
                        }) {
                            return None;
                        }
                        (rs, ids.into_iter().map(String::from).collect())
                    }
                } else {
                    let ids: Vec<&str> = p.split('.').collect();
                    if ids.iter().any(|i| {
                        !identifier(i) || (i.len() > 1 && i.starts_with('0') && numeric(i))
                    }) {
                        return None;
                    }
                    (0u64, ids.into_iter().map(String::from).collect())
                }
            }
        };

        Some(AppVersion {
            compat: Version {
                major,
                minor,
                patch,
                pre,
            },
            rs,
        })
    }

    /// The upstream compatibility version string (`2.6.3` for `2.6.3-rs.1`).
    pub fn compatibility(&self) -> String {
        format!(
            "{}.{}.{}",
            self.compat.major, self.compat.minor, self.compat.patch
        )
    }

    /// The canonical GitHub release tag (`v2.6.3-rs.1`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn tag(&self) -> String {
        format!("v{self}")
    }

    /// Whether this is a prerelease-channel version (identifiers remain after
    /// the `rs.<n>` pair). `2.6.3-rs.1` itself is a stable release.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_prerelease(&self) -> bool {
        !self.compat.pre.is_empty()
    }
}

impl std::fmt::Display for AppVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.{}.{}",
            self.compat.major, self.compat.minor, self.compat.patch
        )?;
        match (self.rs, self.compat.pre.is_empty()) {
            (0, true) => Ok(()),
            (rs, true) => write!(f, "-rs.{rs}"),
            (0, false) => write!(f, "-{}", self.compat.pre.join(".")),
            (rs, false) => write!(f, "-rs.{rs}-{}", self.compat.pre.join(".")),
        }
    }
}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AppVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let core = (self.compat.major, self.compat.minor, self.compat.patch).cmp(&(
            other.compat.major,
            other.compat.minor,
            other.compat.patch,
        ));
        if core != std::cmp::Ordering::Equal {
            return core;
        }
        match self.rs.cmp(&other.rs) {
            std::cmp::Ordering::Equal => {}
            ord => return ord,
        }
        // Same core and counter: remaining prerelease identifiers decide,
        // with the plain release sorting after prereleases (semver rules,
        // applied to `compat` whose core is already known equal).
        self.compat.cmp(&other.compat)
    }
}

/// What this binary is.
#[derive(Clone, Debug, PartialEq)]
pub enum Installed {
    /// Built from a release tag (`0.2.0+abc1234`), possibly with commits after it (`0.2.0+3.abc1234`, which
    /// counts as 0.2.0).
    Release { version: AppVersion, build: String },
    /// Built without a release tag (`20261027.124153+abc1234`), or without any build version.
    Local { build: Option<String> },
}

impl Installed {
    pub fn from_build(build: Option<&str>) -> Installed {
        let Some(build) = build.filter(|b| !b.is_empty()) else {
            return Installed::Local { build: None };
        };
        let release = build.split('+').next().unwrap_or_default();
        match AppVersion::parse(release) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v267_compat_and_app_version_aligned() {
        assert_eq!(oc_util::version::VERSION, "2.6.7");
        assert_eq!(APP_VERSION, "2.6.7-rs.2");
        let app = AppVersion::parse(APP_VERSION).expect("APP_VERSION parses");
        assert_eq!(app.compatibility(), oc_util::version::VERSION);
        assert_eq!(app.rs, 2);
        assert_eq!(app.tag(), "v2.6.7-rs.2");
        assert!(!app.is_prerelease());
    }
}
