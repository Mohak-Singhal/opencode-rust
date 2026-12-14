//! Open (`dialog-open.tsx`), Worktrees (`dialog-workspaces.tsx`), worktree naming and Pair
//! (`dialog-pair.tsx`) dialogs.

mod open;
mod pair;
mod worktrees;

use super::App;

/// `timeAgo` for the Open dialog: `now`, `{m}m`, `{h}h`, `{d}d`, `{mo}mo`, `{y}y`.
pub fn time_ago(ms: i64, now: i64) -> String {
    let s = (now - ms).max(0) / 1000;
    let m = s / 60;
    let h = m / 60;
    let d = h / 24;
    if m < 1 {
        "now".into()
    } else if h < 1 {
        format!("{m}m")
    } else if d < 1 {
        format!("{h}h")
    } else if d < 30 {
        format!("{d}d")
    } else if d < 365 {
        format!("{}mo", d / 30)
    } else {
        format!("{}y", d / 365)
    }
}

/// Worktree slug: lowercase, `[^a-z0-9]+` → `-`, edges trimmed.
pub fn slugify(s: &str) -> String {
    let lower = s.to_lowercase();
    let re = regex::Regex::new(r"[^a-z0-9]+").expect("constant regex pattern is valid");
    re.replace_all(&lower, "-").trim_matches('-').to_string()
}

pub fn random_slug() -> String {
    const ADJ: [&str; 12] = [
        "brave", "calm", "eager", "fancy", "gentle", "happy", "jolly", "kind", "lively", "nimble",
        "proud", "quiet",
    ];
    const NOUN: [&str; 12] = [
        "cabin", "comet", "falcon", "forest", "harbor", "island", "meadow", "otter", "planet",
        "river", "summit", "willow",
    ];
    format!(
        "{}-{}",
        ADJ[rand::random_range(0..ADJ.len())],
        NOUN[rand::random_range(0..NOUN.len())]
    )
}

/// `uqr.renderUnicodeCompact(text, {border: 1})`: light modules are drawn filled.
pub fn qr_compact(text: &str) -> Vec<String> {
    let rendered = oc_util::qr::render_unicode_compact(text, 1);
    if rendered.is_empty() {
        return vec![];
    }
    rendered.split('\n').map(String::from).collect()
}

fn content_width(w: usize) -> usize {
    w.saturating_sub(6)
}

impl App {
    fn project_id(&self) -> Option<String> {
        self.store
            .locations
            .get(&self.location_dir())
            .and_then(|l| l.info.as_ref())
            .map(|i| i.project.id.clone())
            .filter(|p| !p.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(time_ago(0, 30_000), "now");
        assert_eq!(time_ago(0, 5 * 60_000), "5m");
        assert_eq!(time_ago(0, 3 * 3_600_000), "3h");
        assert_eq!(time_ago(0, 40 * 86_400_000), "1mo");
        assert_eq!(slugify("  My New_Feature!! "), "my-new-feature");
        let q = qr_compact("http://localhost:4096/auth/connect/abc");
        assert!(q.len() > 10);
        assert!(q[0].chars().all(|c| c == '█' || c == '▀'));
    }
}

/// The Open dialog's session sources besides the store: its own `session.list` and an exact-ID match.
#[derive(Default)]
pub struct OpenSessions {
    pub recent: Vec<crate::api::types::SessionInfo>,
    pub matched: Option<crate::api::types::SessionInfo>,
    pub filter: String,
}

/// `^ses_[0-9A-Za-z]{26}$`
pub(crate) fn is_session_id(value: &str) -> bool {
    value
        .strip_prefix("ses_")
        .is_some_and(|rest| rest.len() == 26 && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}
