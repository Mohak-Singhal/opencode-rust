//! `core/src/util/wildcard.ts`

pub use oc_util::wildcard::{matches, matches_case, to_regex, to_regex_case};

#[cfg(test)]
mod tests {
    use super::matches;
    #[test]
    fn basics() {
        assert!(matches("read", "*"));
        assert!(matches("/a/b.env", "*.env"));
        assert!(!matches("/a/b.env.example", "*.env"));
        assert!(matches("git status", "git *"));
        assert!(matches("git", "git *"));
        assert!(matches("a.b", "a?b"));
        assert!(!matches("axb", "a.b"));
    }
}
