//! `core/src/util/wildcard.ts`.

pub use oc_util::wildcard::matches;

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn basic() {
        assert!(matches("edit", "edit"));
        assert!(matches("anything", "*"));
        assert!(matches("git status", "git *"));
        assert!(matches("git", "git *"));
        assert!(!matches("gitx", "git *"));
        assert!(matches("a.b", "a.b"));
        assert!(!matches("axb", "a.b"));
        assert!(matches("abc", "a?c"));
        assert!(matches("opencode_session_rename", "opencode_*"));
        assert!(matches("line\nbreak", "line*"));
    }
}
