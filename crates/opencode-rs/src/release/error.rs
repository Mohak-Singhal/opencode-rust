//! `UpgradeError`: the titled, wrapped errors `opencode-rs upgrade` and the update check report.

/// `Updater.UpgradeError`: what failed, why, and what to do next.
#[derive(Clone, Debug, PartialEq)]
pub struct UpgradeError {
    pub title: String,
    pub detail: String,
    pub command: Option<String>,
    pub retry: String,
}

impl UpgradeError {
    pub(super) fn new(
        title: impl Into<String>,
        detail: impl Into<String>,
        retry: impl Into<String>,
    ) -> UpgradeError {
        UpgradeError {
            title: title.into(),
            detail: detail.into(),
            command: None,
            retry: retry.into(),
        }
    }
}

/// `wrap(value, width)` of `handlers/upgrade.ts`.
fn wrap(value: &str, width: usize) -> Vec<String> {
    value
        .split('\n')
        .flat_map(|source| {
            if source.chars().count() <= width {
                return vec![source.to_string()];
            }
            let mut out: Vec<String> = vec![];
            for word in source.split_whitespace() {
                match out.last_mut() {
                    Some(last) if last.chars().count() + word.chars().count() < width => {
                        last.push(' ');
                        last.push_str(word);
                    }
                    _ => out.push(word.to_string()),
                }
            }
            out
        })
        .collect()
}

/// `formatUpgradeError`, for a terminal `columns` wide.
pub fn format_error(e: &UpgradeError, columns: usize) -> String {
    let clean = |v: &str| {
        crate::cli::help::strip_ansi(v)
            .replace('\r', "")
            .trim()
            .to_string()
    };
    let line = |v: &str| clean(v).split_whitespace().collect::<Vec<_>>().join(" ");
    let field = |label: &str, value: &str| {
        let prefix = format!("{label:<9}");
        let width = 24usize.max(61usize.min(columns.saturating_sub(prefix.len() + 10)));
        wrap(value, width)
            .iter()
            .enumerate()
            .map(|(i, l)| {
                if i == 0 {
                    format!("{prefix}{l}")
                } else {
                    format!("{}{l}", " ".repeat(prefix.len()))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let detail = wrap(&clean(&e.detail), 24usize.max(columns.saturating_sub(7))).join("\n");
    let mut out = vec![line(&e.title), String::new(), detail];
    if let Some(c) = &e.command {
        out.push(String::new());
        out.push(field("Command", &line(c)));
    }
    out.push(field("Retry", &line(&e.retry)));
    out.join("\n")
}

impl std::fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&format_error(self, crate::term::columns().unwrap_or(80)))
    }
}

impl std::error::Error for UpgradeError {}

/// `errorDetail`: the error and its causes.
pub(super) fn error_detail(e: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![e.to_string()];
    let mut source = e.source();
    while let Some(s) = source {
        let text = s.to_string();
        if !parts.iter().any(|p| p.contains(&text)) {
            parts.push(text);
        }
        source = s.source();
    }
    parts.join(": ")
}
