//! Port of upstream `gitgraph/parser.ts`.
use super::types::{
    GitGraphBranch, GitGraphCommit, GitGraphCommitType, GitGraphDiagram, GitGraphDirection,
};
use crate::merman::core::mermaid::{
    first_meaningful_mermaid_line, meaningful_numbered_mermaid_lines, strip_mermaid_quotes,
};
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

fn header_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^gitGraph(?:\s+(LR|TB|BT))?\s*:?$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn accessibility_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^acc(?:Title|Descr)(?::|\s|$)")
            .expect("constant regex pattern is valid")
    });
    &R
}

fn err(line: usize, src: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::new(MermaidDiagramKind::GitGraph, line, src)
}
fn err_r(line: usize, src: &str, reason: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::with_reason(MermaidDiagramKind::GitGraph, line, src, reason)
}

pub fn is_mermaid_gitgraph_diagram(content: &str) -> bool {
    header_re()
        .is_match(
            first_meaningful_mermaid_line(content)
                .as_deref()
                .unwrap_or(""),
        )
        .unwrap_or(false)
}

/// Branches, commits and branch heads built up while parsing.
struct GitState {
    branches: Vec<GitGraphBranch>,
    commits: Vec<GitGraphCommit>,
    heads: HashMap<String, Option<String>>,
    ids: HashSet<String>,
    current: String,
    generated: usize,
}

type ParseResult<T = ()> = Result<T, MermaidSyntaxError>;

pub fn parse_mermaid_gitgraph_diagram(
    content: &str,
) -> Result<GitGraphDiagram, MermaidSyntaxError> {
    let first = first_meaningful_mermaid_line(content).unwrap_or_default();
    if !header_re().is_match(&first).unwrap_or(false) {
        return Err(err_r(1, &first, "GitGraph header is required"));
    }
    let mut st = GitState::new();
    let mut direction = GitGraphDirection::Lr;
    let mut in_acc = false;
    let mut header_seen = false;

    for source in meaningful_numbered_mermaid_lines(content) {
        let line = strip_comment(&source.text);
        if in_acc {
            if line == "}" {
                in_acc = false;
            }
            continue;
        }
        if FancyRegex::new(r"(?i)^accDescr\s*\{$")
            .expect("constant regex pattern is valid")
            .is_match(&line)
            .unwrap_or(false)
        {
            in_acc = true;
            continue;
        }
        if line.is_empty()
            || accessibility_re().is_match(&line).unwrap_or(false)
            || FancyRegex::new(r"(?i)^title(?:\s|$)")
                .expect("constant regex pattern is valid")
                .is_match(&line)
                .unwrap_or(false)
        {
            continue;
        }

        if let Ok(Some(m)) = header_re().captures(&line) {
            if header_seen {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "GitGraph header can only appear once",
                ));
            }
            header_seen = true;
            if let Some(g) = m.get(1) {
                direction =
                    GitGraphDirection::from_str_upper(g.as_str()).unwrap_or(GitGraphDirection::Lr);
            }
            continue;
        }
        let mut toks = tokenize(&line);
        if toks.is_empty() {
            continue;
        }
        let command = toks.remove(0);
        let op = command.to_ascii_lowercase();
        let ln = source.line_number;
        match op.as_str() {
            "commit" => st.commit(toks, ln, &line)?,
            "branch" => st.branch(&toks, ln, &line)?,
            "checkout" | "switch" => st.checkout(&op, &toks, ln, &line)?,
            "merge" => st.merge(&toks, ln, &line)?,
            "cherry-pick" => {
                return Err(err_r(ln, &line, "Cherry-pick is not supported"));
            }
            _ => return Err(err(ln, &line)),
        }
    }

    Ok(GitGraphDiagram {
        direction,
        branches: st.ordered_branches(),
        commits: st.commits,
    })
}

impl GitState {
    fn new() -> Self {
        let mut heads: HashMap<String, Option<String>> = HashMap::new();
        heads.insert("main".into(), None);
        GitState {
            branches: vec![GitGraphBranch {
                name: "main".into(),
                order: Some(0),
                head: None,
            }],
            commits: Vec::new(),
            heads,
            ids: HashSet::new(),
            current: "main".to_string(),
            generated: 1,
        }
    }

    /// `explicit`, or the next generated `commit-N` id.
    fn commit_id(&mut self, explicit: Option<String>) -> String {
        explicit.unwrap_or_else(|| {
            let v = format!("commit-{}", self.generated);
            self.generated += 1;
            v
        })
    }

    fn current_head(&self) -> Option<String> {
        self.heads.get(&self.current).cloned().flatten()
    }

    /// Appends a commit on the current branch and moves its head.
    fn push_commit(&mut self, commit: GitGraphCommit) {
        let id = commit.id.clone();
        self.commits.push(commit);
        self.ids.insert(id.clone());
        self.heads.insert(self.current.clone(), Some(id));
    }

    fn commit(&mut self, mut toks: Vec<String>, ln: usize, line: &str) -> ParseResult {
        let shorthand = if !toks.is_empty() && is_quoted(&toks[0]) {
            Some(strip_mermaid_quotes(&toks.remove(0)))
        } else {
            None
        };
        let attrs = parse_attributes(&toks, ln, line, &["id", "msg", "tag", "type"])?;
        let id = self.commit_id(single(&attrs, "id", ln, line)?);
        if id.is_empty() {
            return Err(err_r(ln, line, "GitGraph commit id cannot be empty"));
        }
        if self.ids.contains(&id) {
            return Err(err_r(ln, line, &format!("Duplicate commit id \"{id}\"")));
        }
        let ctype = parse_commit_type(single(&attrs, "type", ln, line)?, ln, line)?;
        let parent = self.current_head();
        let message = single(&attrs, "msg", ln, line)?.or(shorthand);
        self.push_commit(GitGraphCommit {
            id,
            message,
            tags: attrs.get("tag").cloned().unwrap_or_default(),
            commit_type: ctype,
            branch: self.current.clone(),
            parents: parent.map(|p| vec![p]).unwrap_or_default(),
        });
        Ok(())
    }

    fn branch(&mut self, toks: &[String], ln: usize, line: &str) -> ParseResult {
        if toks.is_empty() {
            return Err(err_r(ln, line, "GitGraph branch name cannot be empty"));
        }
        let name = strip_mermaid_quotes(&toks[0]);
        if name.is_empty() {
            return Err(err_r(ln, line, "GitGraph branch name cannot be empty"));
        }
        if self.heads.contains_key(&name) {
            return Err(err_r(ln, line, &format!("Duplicate branch \"{name}\"")));
        }
        let attrs = parse_attributes(&toks[1..], ln, line, &["order"])?;
        let order_raw = single(&attrs, "order", ln, line)?;
        let order = match &order_raw {
            None => None,
            Some(v) => {
                let n: i64 = v.parse().map_err(|_| {
                    err_r(
                        ln,
                        line,
                        "GitGraph branch order must be a non-negative integer",
                    )
                })?;
                if n < 0 {
                    return Err(err_r(
                        ln,
                        line,
                        "GitGraph branch order must be a non-negative integer",
                    ));
                }
                Some(n)
            }
        };
        self.branches.push(GitGraphBranch {
            name: name.clone(),
            order,
            head: None,
        });
        let head = self.current_head();
        self.heads.insert(name.clone(), head);
        self.current = name;
        Ok(())
    }

    fn checkout(&mut self, op: &str, toks: &[String], ln: usize, line: &str) -> ParseResult {
        if toks.len() != 1 {
            return Err(err_r(
                ln,
                line,
                &format!("GitGraph {op} requires one branch"),
            ));
        }
        let name = strip_mermaid_quotes(&toks[0]);
        if !self.heads.contains_key(&name) {
            return Err(err_r(ln, line, &format!("Unknown branch \"{name}\"")));
        }
        self.current = name;
        Ok(())
    }

    fn merge(&mut self, toks: &[String], ln: usize, line: &str) -> ParseResult {
        if toks.is_empty() {
            return Err(err_r(ln, line, "GitGraph merge requires a branch"));
        }
        let branch = strip_mermaid_quotes(&toks[0]);
        if !self.heads.contains_key(&branch) {
            return Err(err_r(ln, line, &format!("Unknown branch \"{branch}\"")));
        }
        if branch == self.current {
            return Err(err_r(
                ln,
                line,
                "GitGraph cannot merge a branch into itself",
            ));
        }
        let cur_head = self.current_head();
        let merged_head = self.heads.get(&branch).cloned().flatten();
        let Some(cur_head) = cur_head else {
            return Err(err_r(
                ln,
                line,
                &format!("Branch \"{}\" has no commits", self.current),
            ));
        };
        let Some(merged_head) = merged_head else {
            return Err(err_r(
                ln,
                line,
                &format!("Branch \"{branch}\" has no commits"),
            ));
        };
        if cur_head == merged_head {
            return Err(err_r(
                ln,
                line,
                &format!("Branches already share head \"{merged_head}\""),
            ));
        }
        let attrs = parse_attributes(&toks[1..], ln, line, &["id", "tag", "type"])?;
        let id = self.commit_id(single(&attrs, "id", ln, line)?);
        if self.ids.contains(&id) {
            return Err(err_r(ln, line, &format!("Duplicate commit id \"{id}\"")));
        }
        let ctype = parse_commit_type(single(&attrs, "type", ln, line)?, ln, line)?;
        self.push_commit(GitGraphCommit {
            id,
            message: None,
            tags: attrs.get("tag").cloned().unwrap_or_default(),
            commit_type: ctype,
            branch: self.current.clone(),
            parents: vec![cur_head, merged_head],
        });
        Ok(())
    }

    /// Branches with their final heads, in `orderBranches` order: main first, then unordered in creation
    /// order, then ordered by (order, index).
    fn ordered_branches(&mut self) -> Vec<GitGraphBranch> {
        for b in self.branches.iter_mut() {
            b.head = self.heads.get(&b.name).cloned().flatten();
        }
        let branches = &self.branches;
        let mut unordered: Vec<GitGraphBranch> = Vec::new();
        let mut ordered: Vec<(i64, usize, GitGraphBranch)> = Vec::new();
        for (idx, b) in branches.iter().enumerate().skip(1) {
            match b.order {
                None => unordered.push(b.clone()),
                Some(o) => ordered.push((o, idx, b.clone())),
            }
        }
        let main = branches[0].clone();
        let mut out = vec![main];
        out.extend(unordered);
        ordered.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        out.extend(ordered.into_iter().map(|(_, _, b)| b));
        out
    }
}

fn is_quoted(s: &str) -> bool {
    let b = s.as_bytes();
    s.len() >= 2
        && ((b[0] == b'"' && b[s.len() - 1] == b'"') || (b[0] == b'\'' && b[s.len() - 1] == b'\''))
}

fn tokenize(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut tok = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        if (ch == '"' || ch == '\'') && (quote.is_none() || quote == Some(ch)) {
            quote = if quote == Some(ch) { None } else { Some(ch) };
            tok.push(ch);
            continue;
        }
        if ch.is_whitespace() && quote.is_none() {
            if !tok.is_empty() {
                out.push(std::mem::take(&mut tok));
            }
            continue;
        }
        tok.push(ch);
    }
    if quote.is_some() {
        return vec![line.to_string()];
    }
    if !tok.is_empty() {
        out.push(tok);
    }
    out
}

fn parse_attributes(
    tokens: &[String],
    line_no: usize,
    line: &str,
    allowed: &[&str],
) -> Result<HashMap<String, Vec<String>>, MermaidSyntaxError> {
    let mut result: HashMap<String, Vec<String>> = HashMap::new();
    let mut i = 0;
    while i < tokens.len() {
        let kt = &tokens[i];
        let (key, inline) = match kt.find(':') {
            Some(p) => (kt[..p].to_ascii_lowercase(), kt[p + 1..].to_string()),
            None => (kt.to_ascii_lowercase(), String::new()),
        };
        if !allowed.contains(&key.as_str()) {
            return Err(err_r(
                line_no,
                line,
                &format!("Unsupported GitGraph attribute \"{key}\""),
            ));
        }
        let value = if !inline.is_empty() {
            inline
        } else {
            i += 1;
            tokens.get(i).cloned().ok_or_else(|| {
                err_r(
                    line_no,
                    line,
                    &format!("GitGraph attribute \"{key}\" requires a value"),
                )
            })?
        };
        result
            .entry(key)
            .or_default()
            .push(strip_mermaid_quotes(&value));
        i += 1;
    }
    Ok(result)
}

fn single(
    attrs: &HashMap<String, Vec<String>>,
    key: &str,
    line_no: usize,
    line: &str,
) -> Result<Option<String>, MermaidSyntaxError> {
    match attrs.get(key) {
        Some(v) if v.len() > 1 => Err(err_r(
            line_no,
            line,
            &format!("GitGraph attribute \"{key}\" cannot repeat"),
        )),
        Some(v) => Ok(v.first().cloned()),
        None => Ok(None),
    }
}

fn parse_commit_type(
    v: Option<String>,
    line_no: usize,
    line: &str,
) -> Result<GitGraphCommitType, MermaidSyntaxError> {
    let Some(v) = v else {
        return Ok(GitGraphCommitType::Normal);
    };
    match v.to_ascii_uppercase().as_str() {
        "NORMAL" => Ok(GitGraphCommitType::Normal),
        "REVERSE" => Ok(GitGraphCommitType::Reverse),
        "HIGHLIGHT" => Ok(GitGraphCommitType::Highlight),
        _ => Err(err_r(
            line_no,
            line,
            &format!("Unknown GitGraph commit type \"{v}\""),
        )),
    }
}

fn strip_comment(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut quote: Option<char> = None;
    for i in 0..chars.len().saturating_sub(1) {
        let ch = chars[i];
        if (ch == '"' || ch == '\'') && (quote.is_none() || quote == Some(ch)) {
            quote = if quote == Some(ch) { None } else { Some(ch) };
            continue;
        }
        if quote.is_none() && ch == '%' && chars[i + 1] == '%' {
            return chars[..i].iter().collect::<String>().trim().to_string();
        }
    }
    value.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_full() {
        let d = parse_mermaid_gitgraph_diagram("gitGraph TB:\n      commit id: \"init\"\n      branch feature order: 1\n      commit id: \"api\" msg: \"Add API\" tag: \"ready\"\n      checkout main\n      commit id: \"docs\" type: HIGHLIGHT\n      merge feature id: \"merge-feature\"").unwrap();
        assert_eq!(d.direction, GitGraphDirection::Tb);
        assert_eq!(d.branches.len(), 2);
        assert_eq!(d.branches[0].head.as_deref(), Some("merge-feature"));
        assert_eq!(d.commits.len(), 4);
        assert_eq!(d.commits[1].message.as_deref(), Some("Add API"));
        assert_eq!(d.commits[1].tags, vec!["ready".to_string()]);
        assert_eq!(
            d.commits[3].parents,
            vec!["docs".to_string(), "api".to_string()]
        );
    }
    #[test]
    fn generated_ids_and_order() {
        let d = parse_mermaid_gitgraph_diagram("gitGraph\n commit\n commit").unwrap();
        assert_eq!(
            d.commits.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["commit-1", "commit-2"]
        );
        let d = parse_mermaid_gitgraph_diagram("gitGraph\n      commit id: base\n      branch later order: 2\n      checkout main\n      branch ordinary\n      checkout main\n      branch earlier order: 1").unwrap();
        assert_eq!(
            d.branches
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>(),
            vec!["main", "ordinary", "earlier", "later"]
        );
    }
    #[test]
    fn shorthand_and_comment_in_quotes() {
        let d = parse_mermaid_gitgraph_diagram("gitGraph\n      commit \"Initial release\"\n      branch feature\n      checkout main\n      commit id: next").unwrap();
        assert_eq!(d.commits[0].message.as_deref(), Some("Initial release"));
        assert_eq!(d.branches[0].head.as_deref(), Some("next"));
        assert_eq!(d.branches[1].head.as_deref(), Some("commit-1"));
        let d = parse_mermaid_gitgraph_diagram(
            "gitGraph\n commit id: \"release%%candidate\" %% comment",
        )
        .unwrap();
        assert_eq!(d.commits[0].id, "release%%candidate");
    }
    #[test]
    fn errors() {
        let e = parse_mermaid_gitgraph_diagram("gitGraph\n checkout missing").unwrap_err();
        assert_eq!(
            (e.line_number, e.reason.as_str()),
            (2, "Unknown branch \"missing\"")
        );
        assert_eq!(
            parse_mermaid_gitgraph_diagram("gitGraph\n cherry-pick id: one")
                .unwrap_err()
                .reason,
            "Cherry-pick is not supported"
        );
        assert!(
            parse_mermaid_gitgraph_diagram("gitGraph\n commit id: same\n commit id: same")
                .unwrap_err()
                .reason
                .contains("Duplicate commit id \"same\"")
        );
        assert!(
            parse_mermaid_gitgraph_diagram(
                "gitGraph\n branch feature\n checkout main\n branch feature"
            )
            .unwrap_err()
            .reason
            .contains("Duplicate branch \"feature\"")
        );
        assert!(
            parse_mermaid_gitgraph_diagram(
                "gitGraph\n branch feature\n commit id: work\n checkout main\n merge feature"
            )
            .unwrap_err()
            .reason
            .contains("Branch \"main\" has no commits")
        );
        assert!(
            parse_mermaid_gitgraph_diagram("commit id: missing-header")
                .unwrap_err()
                .reason
                .contains("GitGraph header is required")
        );
        assert!(
            parse_mermaid_gitgraph_diagram("gitGraph\n commit\n gitGraph")
                .unwrap_err()
                .reason
                .contains("GitGraph header can only appear once")
        );
    }
    #[test]
    fn detects_only_gitgraph() {
        assert!(is_mermaid_gitgraph_diagram(
            "%% comment\ngitGraph LR:\n commit"
        ));
        assert!(!is_mermaid_gitgraph_diagram("graph LR\n A --> B"));
    }
}
