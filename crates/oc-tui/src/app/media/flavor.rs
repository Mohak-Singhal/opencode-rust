/// Path flavor of a server directory: Windows for a drive (`C:/`, `C:\`) or UNC (`\\`) root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Flavor {
    Posix,
    Windows,
}

impl Flavor {
    pub(super) fn of(path: &str) -> Self {
        let bytes = path.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        if drive || path.starts_with("\\\\") {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    pub(super) fn sep(self) -> char {
        match self {
            Self::Posix => '/',
            Self::Windows => '\\',
        }
    }

    pub(super) fn is_sep(self, c: char) -> bool {
        c == '/' || (self == Self::Windows && c == '\\')
    }

    pub(super) fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => path.starts_with('/'),
            Self::Windows => {
                let bytes = path.as_bytes();
                matches!(bytes.first(), Some(b'/' | b'\\'))
                    || (bytes.len() >= 3
                        && bytes[0].is_ascii_alphabetic()
                        && bytes[1] == b':'
                        && matches!(bytes[2], b'/' | b'\\'))
            }
        }
    }

    pub(super) fn basename(self, path: &str) -> &str {
        let path = match self {
            Self::Windows
                if path.len() >= 2
                    && path.as_bytes()[0].is_ascii_alphabetic()
                    && path.as_bytes()[1] == b':' =>
            {
                &path[2..]
            }
            _ => path,
        };
        path.trim_end_matches(|c| self.is_sep(c))
            .rsplit(|c| self.is_sep(c))
            .next()
            .unwrap_or_default()
    }

    pub(super) fn segments(self, path: &str) -> Vec<&str> {
        path.split(|c| self.is_sep(c))
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// `path.normalize` for absolute results: `.`/`..` fold, `..` above a root drops.
    pub(super) fn normalize(self, path: &str) -> String {
        let absolute = self.is_absolute(path);
        let bytes = path.as_bytes();
        let unc = self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char);
        let drive = self == Self::Windows
            && bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':';
        let root = if unc {
            // UNC root (`\\server\share\`): the leading double separator stays.
            "\\\\".to_string()
        } else if drive {
            path[..2].to_string()
        } else if absolute {
            self.sep().to_string()
        } else {
            String::new()
        };
        let mut out: Vec<&str> = Vec::new();
        for (index, seg) in self.segments(path).into_iter().enumerate() {
            // The drive letter is carried by the root, not repeated as a segment.
            if drive && index == 0 && seg.eq_ignore_ascii_case(&root) {
                continue;
            }
            match seg {
                "." => {}
                ".." => {
                    if out.last().is_some_and(|last| *last != "..") {
                        out.pop();
                    } else if !absolute {
                        out.push("..");
                    }
                }
                seg => out.push(seg),
            }
        }
        let mut result = root;
        if !result.is_empty() && !result.ends_with(self.sep()) {
            result.push(self.sep());
        }
        result.push_str(&out.join(&self.sep().to_string()));
        if result.is_empty() {
            result.push('.');
        }
        result
    }

    pub(super) fn join(self, parts: &[&str]) -> String {
        let parts: Vec<&str> = parts
            .iter()
            .copied()
            .filter(|part| !part.is_empty())
            .collect();
        self.normalize(&parts.join(&self.sep().to_string()))
    }

    /// `path.resolve` over an absolute base (the session directory): a rooted path wins.
    pub(super) fn resolve_from(self, base: &str, file: &str) -> String {
        if self.is_absolute(file) {
            // win32: a rooted path without a drive (`\tmp\x.mp4`) resolves onto
            // the base's drive (or UNC root); a drive/UNC path stands alone.
            if self == Self::Windows && !self.has_own_root(file) {
                let root = self.base_root(base);
                if !root.is_empty() {
                    return self.normalize(&format!("{root}{file}"));
                }
            }
            self.normalize(file)
        } else {
            self.normalize(&format!(
                "{}{}{}",
                base.trim_end_matches(|c| self.is_sep(c)),
                self.sep(),
                file
            ))
        }
    }

    /// Whether `path` carries its own root: a drive (`C:`) or a UNC prefix.
    pub(super) fn has_own_root(self, path: &str) -> bool {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return true;
        }
        self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char)
    }

    /// The root of an absolute base: its drive (`C:`) or UNC `\\server\share`.
    pub(super) fn base_root(self, base: &str) -> String {
        let bytes = base.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return base[..2].to_string();
        }
        if self == Self::Windows
            && bytes.len() >= 2
            && self.is_sep(bytes[0] as char)
            && self.is_sep(bytes[1] as char)
        {
            let segs = self.segments(base);
            if segs.len() >= 2 {
                return format!("\\\\{}{}{}", segs[0], self.sep(), segs[1]);
            }
            if let Some(server) = segs.first() {
                return format!("\\\\{server}");
            }
        }
        String::new()
    }
}
