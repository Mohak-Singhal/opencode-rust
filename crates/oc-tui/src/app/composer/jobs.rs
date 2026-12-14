//! Job ownership, script labels, busy tab choice and session family walks.

use super::BusyCounts;
use crate::api::types::{Content, JobInfo};

/// `ownedJobs`: the running jobs in a session's tree. A subagent job belongs to the child it runs, which may sit
/// below a parent whose info is not loaded.
pub fn owned_jobs<'a>(
    jobs: &[&'a JobInfo],
    session: &str,
    parent: impl Fn(&str) -> Option<String>,
) -> Vec<&'a JobInfo> {
    jobs.iter()
        .filter(|job| {
            let subagent = job.kind == "subagent";
            let mut seen = std::collections::HashSet::new();
            let mut current = if subagent {
                job.child_session_id.clone()
            } else {
                Some(job.session_id.clone())
            };
            while let Some(c) = current {
                if c == session {
                    return true;
                }
                if !seen.insert(c.clone()) {
                    return false;
                }
                // A subagent job runs in the direct child of the session that started it.
                current = parent(&c).or_else(|| {
                    (subagent && job.child_session_id.as_deref() == Some(c.as_str()))
                        .then(|| job.session_id.clone())
                });
            }
            false
        })
        .copied()
        .collect()
}

/// The label of a background Code Mode job comes from the execute call that yielded it.
pub fn script_label(messages: &[crate::api::types::Message], job: &JobInfo) -> String {
    let code = messages
        .iter()
        .filter(|message| message.kind == "assistant")
        .flat_map(|message| &message.content)
        .filter_map(|part| match part {
            Content::Tool(tool)
                if tool.name == "execute"
                    && tool.state.status == "completed"
                    && tool
                        .state
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("jobID"))
                        .and_then(|v| v.as_str())
                        == Some(job.id.as_str()) =>
            {
                tool.state.input.get("code").and_then(|v| v.as_str())
            }
            _ => None,
        })
        .filter_map(|code| code.lines().map(str::trim).find(|line| !line.is_empty()))
        .next_back();
    code.map(str::to_owned)
        .or_else(|| job.title.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Script".into())
}

/// `busyTab`: the tab the picker opens on when nothing asks for one: the first that has something running, else
/// Subagents.
pub fn busy_tab(counts: BusyCounts) -> &'static str {
    if counts.scripts > 0 {
        "scripts"
    } else if counts.subagents > 0 {
        "subagents"
    } else if counts.shells > 0 {
        "shell"
    } else {
        "subagents"
    }
}

/// `sessionFamily`: depth-first walk of the family tree under the root with tree prefixes.
pub fn session_family(
    sessions: &[(String, Option<String>)],
    session: &str,
) -> Vec<(String, String)> {
    let by: std::collections::HashMap<&str, Option<&str>> = sessions
        .iter()
        .map(|(i, p)| (i.as_str(), p.as_deref()))
        .collect();
    if !by.contains_key(session) {
        return vec![];
    }
    let mut root = session;
    let mut seen = std::collections::HashSet::new();
    while let Some(Some(p)) = by.get(root) {
        if !by.contains_key(p) || !seen.insert(*p) {
            break;
        }
        root = p;
    }
    // `visited` stops the recursion on a parent cycle in server data (it would overflow the stack).
    fn walk<'a>(
        parent: &str,
        ancestors: &[bool],
        sessions: &'a [(String, Option<String>)],
        visited: &mut std::collections::HashSet<&'a str>,
        out: &mut Vec<(String, String)>,
    ) {
        let group: Vec<&String> = sessions
            .iter()
            .filter(|(i, p)| p.as_deref() == Some(parent) && !visited.contains(i.as_str()))
            .map(|(i, _)| i)
            .collect();
        visited.extend(group.iter().map(|i| i.as_str()));
        for (i, id) in group.iter().enumerate() {
            let last = i == group.len() - 1;
            let prefix = if ancestors.is_empty() {
                String::new()
            } else {
                ancestors[1..]
                    .iter()
                    .map(|a| if *a { "   " } else { "│  " })
                    .collect::<String>()
                    + if last { "└─ " } else { "├─ " }
            };
            out.push((id.to_string(), prefix));
            let mut next = ancestors.to_vec();
            next.push(last);
            walk(id, &next, sessions, visited, out);
        }
    }
    let mut out = Vec::new();
    let mut visited = std::collections::HashSet::from([root]);
    walk(root, &[], sessions, &mut visited, &mut out);
    out
}
