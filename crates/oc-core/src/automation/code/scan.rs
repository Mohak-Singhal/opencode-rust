//! Static scan of a program: the tools it calls and the permissions its globals need.

use super::*;

/// What a program reaches, found statically (`ProgramScan`): the tools it calls and the extension permissions its
/// globals need (`fetch` → `webfetch`; `Bun` → `read`, `edit`, `external_directory`).
#[derive(Debug, Clone, PartialEq)]
pub struct Scanned {
    pub tools: Vec<String>,
    pub actions: Vec<String>,
}

/// Script text is immutable. Only the static scan is cached (16 programs), never tool registrations or permission
/// decisions.
type ScanCache = Vec<(String, Result<Scanned, String>)>;

static SCANS: std::sync::LazyLock<parking_lot::Mutex<ScanCache>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(Vec::new()));

/// `scan(code)`: what the program reaches, or why it cannot be an automation: it does not parse, or reaches a
/// forbidden tool.
pub fn scan(code: &str) -> Result<Scanned, String> {
    if let Some((_, cached)) = SCANS.lock().iter().find(|(c, _)| c == code) {
        return cached.clone();
    }
    let scanned = scan_program(code);
    let mut scans = SCANS.lock();
    if scans.len() == 16 {
        let _ = scans.remove(0);
    }
    scans.push((code.to_string(), scanned.clone()));
    scanned
}

fn scan_program(code: &str) -> Result<Scanned, String> {
    let scanned = oc_codemode::scan::scan_program(code, &["fetch", "Bun"], &["slice"])
        .map_err(|d| d.message)?;
    if let Some(path) = scanned
        .tools
        .iter()
        .find(|p| FORBIDDEN_TOOLS.contains(&p.as_str()))
    {
        return Err(format!("Tool {path} cannot be used inside an automation"));
    }
    Ok(Scanned {
        actions: extension_actions(&scanned),
        tools: scanned.tools,
    })
}

/// What a `Bun.file(...)` result is only read through.
const BUN_FILE_READ_MEMBERS: [&str; 10] = [
    "name",
    "type",
    "size",
    "lastModified",
    "text",
    "json",
    "bytes",
    "arrayBuffer",
    "exists",
    "stat",
];

/// `extensionActions(scanned)`: the permissions the program's globals need. Referenced file access is approved even
/// while `full_codemode` is off, so turning it on later doesn't grant it unattended.
fn extension_actions(scanned: &oc_codemode::scan::ProgramScan) -> Vec<String> {
    let mut actions: Vec<String> = Vec::new();
    let mut add = |action: &str| {
        if !actions.iter().any(|a| a == action) {
            actions.push(action.to_string());
        }
    };
    if scanned.global("fetch").is_some() {
        add("webfetch");
    }
    let bun = scanned.global("Bun").unwrap_or_default();
    if scanned.has_module("bun") || bun.iter().any(|u| u.member.is_none()) {
        add("read");
        add("edit");
        add("external_directory");
    }
    for use_ in bun {
        let member = use_.member.as_deref();
        if matches!(member, Some("file" | "Glob")) {
            add("read");
        }
        let writes = member == Some("write")
            || (member == Some("file")
                && use_
                    .result_members
                    .iter()
                    .any(|m| !BUN_FILE_READ_MEMBERS.contains(&m.as_deref().unwrap_or_default())));
        if writes {
            add("edit");
        }
        if matches!(member, Some("file" | "Glob" | "write")) {
            add("external_directory");
        }
    }
    actions
}

pub(super) fn dedupe(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.clone()))
        .collect()
}
