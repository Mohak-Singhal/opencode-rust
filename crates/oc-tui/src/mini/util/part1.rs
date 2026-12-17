#[allow(unused_imports)]
use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            format_path(Some("..cache/result.txt"), "/work/project", None),
            "..cache/result.txt"
        );
        assert_eq!(
            format_path(Some("../shared/result.txt"), "/work/project", None),
            "/work/shared/result.txt"
        );
        assert_eq!(
            format_path(Some("/work/project"), "/work/project", None),
            "."
        );
        assert_eq!(
            format_path(Some("/home/u/x/y"), "/home/u/p", Some("/home/u")),
            "~/x/y"
        );
        assert_eq!(format_path(Some("src/a.ts"), "/w", None), "src/a.ts");
    }

    // `path-format.ts` with Windows bases goes through `path.win32` on every platform.
    #[test]
    fn windows_paths() {
        assert_eq!(
            format_path(Some(r"C:\work\project\src\a.ts"), r"C:\work\project", None),
            "src/a.ts"
        );
        assert_eq!(
            format_path(Some("src/a.ts"), r"C:\work\project", None),
            "src/a.ts"
        );
        assert_eq!(
            format_path(Some(r"c:\WORK\project"), r"C:\work\project", None),
            "."
        );
        assert_eq!(
            format_path(Some(r"..\shared\x.txt"), r"C:\work\project", None),
            "C:/work/shared/x.txt"
        );
        assert_eq!(
            format_path(Some(r"\top\x.txt"), r"C:\work\project", None),
            "/top/x.txt"
        );
        assert_eq!(
            format_path(Some(r"D:\other\x.txt"), r"C:\work\project", None),
            "D:/other/x.txt"
        );
        assert_eq!(
            format_path(
                Some("C:/Users/u/outside/folder"),
                r"C:\Users\u\project",
                Some(r"C:\Users\u")
            ),
            "~/outside/folder"
        );
        assert_eq!(
            format_path(Some(r"\\srv\share\a\b"), r"\\srv\share\a", None),
            "b"
        );
        assert_eq!(format_path(Some(r"C:\x"), "/posix/base", None), "C:/x");
        assert_eq!(abbreviate_home(r"C:\Users\u", r"C:\Users\u"), "~");
        assert_eq!(
            abbreviate_home(r"C:\Users\other", r"C:\Users\u"),
            r"C:\Users\other"
        );
    }

    #[test]
    fn slash_heads() {
        let h = parse_slash_head("/review now please").unwrap();
        assert_eq!(
            (h.name.as_str(), h.arguments.as_str(), h.end),
            ("review", "now please", 7)
        );
        let h = parse_slash_head("/new").unwrap();
        assert_eq!(
            (h.name.as_str(), h.arguments.as_str(), h.end),
            ("new", "", 4)
        );
        assert!(parse_slash_head("x").is_none());
    }

    #[test]
    fn triggers() {
        assert_eq!(mention_trigger_index("hi @fo"), Some(3));
        assert_eq!(mention_trigger_index("a@b"), None);
        assert_eq!(slash_trigger_index("/rev"), Some(0));
        assert_eq!(slash_trigger_index("x /rev"), Some(2));
        assert_eq!(slash_trigger_index("a/b"), None);
        assert_eq!(slash_trigger_index("/a b"), None);
    }

    #[test]
    fn currency() {
        assert_eq!(money(0.0123), "$0.01");
        assert_eq!(money(1234.5), "$1,234.50");
    }
}
