//! Pure classification helpers for session context usage
//! (`core/src/session/context-usage-classify.ts`).

use serde_json::Value;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum BucketID {
    Codemode,
    Files,
    Shell,
    Agents,
    Media,
    Compaction,
    #[default]
    Notices,
    Skills,
    AgentsGlobal,
    AgentsLocal,
    Mcp,
    CmCatalog,
    Baseline,
    Reasoning,
    Chat,
}

impl BucketID {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Codemode => "codemode",
            Self::Files => "files",
            Self::Shell => "shell",
            Self::Agents => "agents",
            Self::Media => "media",
            Self::Compaction => "compaction",
            Self::Notices => "notices",
            Self::Skills => "skills",
            Self::AgentsGlobal => "agents_global",
            Self::AgentsLocal => "agents_local",
            Self::Mcp => "mcp",
            Self::CmCatalog => "cm_catalog",
            Self::Baseline => "baseline",
            Self::Reasoning => "reasoning",
            Self::Chat => "chat",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GlobalPaths {
    pub home: String,
    pub config: String,
}

const FILE_INNER: &[&str] = &["read", "edit", "write", "grep", "glob", "ls"];
const FILE_DIRECT: &[&str] = &["read", "edit", "write", "grep", "glob", "ls", "list"];
const SHELL_TOOLS: &[&str] = &["shell", "bash"];

/// JS string length (UTF-16 code units), as every `.length` upstream counts.
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn norm(s: &str) -> String {
    s.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn str_field(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

/// `compact(s, max = 48)`: collapse whitespace runs, trim, take the first `max` chars.
pub fn compact(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut last_space = true; // also trims the leading edge
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim_end().chars().take(max).collect()
}

/// Estimates tokens from chars (4.0 prose default; pass 3.5 for dense code, schemas, or tool I/O).
/// `Math.round` rounds halves up.
pub fn estimate_tokens(chars: i64, cpt: f64) -> i64 {
    if chars > 0 {
        (chars as f64 / cpt + 0.5).floor() as i64
    } else {
        0
    }
}

pub fn prompt_chars_per_token(source: &str) -> f64 {
    if source == "core/codemode" || source.starts_with("tool/") || source.starts_with("api/") {
        3.5
    } else {
        4.0
    }
}

pub fn is_global_agents_path(raw_path: &str, paths: &GlobalPaths) -> bool {
    let n = norm(raw_path);
    let cfg = norm(&paths.config);
    if !cfg.is_empty() && n.starts_with(&format!("{cfg}/")) {
        return true;
    }
    let home = norm(&paths.home);
    !home.is_empty() && n.starts_with(&format!("{home}/."))
}

pub fn bucket_for_source(key: &str) -> BucketID {
    match key {
        "core/codemode" | "core/codemode-agents" => BucketID::CmCatalog,
        "core/mcp-guidance" => BucketID::Mcp,
        "core/skill-guidance" => BucketID::Skills,
        "core/instructions" | "core/cwd-instructions" => BucketID::AgentsLocal,
        _ => BucketID::Baseline,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallClass {
    pub cat: BucketID,
    pub label: String,
    pub is_cm: bool,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Files,
    Shell,
    Other,
}

pub fn classify_tool_call(
    name: &str,
    input: Option<&Value>,
    metadata: Option<&Value>,
) -> ToolCallClass {
    let inp = input.filter(|v| v.is_object());
    if name == "execute" {
        let empty: &[Value] = &[];
        let calls: &[Value] = metadata
            .filter(|v| v.is_object())
            .and_then(|m| m.get("toolCalls"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(empty);
        let mut kinds: Vec<Kind> = Vec::new();
        let (mut path, mut cmd, mut tool) = (String::new(), String::new(), String::new());
        for c in calls {
            if !c.is_object() {
                continue;
            }
            let inner = str_field(c.get("tool"));
            if tool.is_empty() {
                tool = inner.clone();
            }
            let ci = c.get("input").filter(|v| v.is_object());
            if path.is_empty() {
                path = str_field(ci.and_then(|i| i.get("path")));
            }
            if cmd.is_empty() {
                cmd = str_field(ci.and_then(|i| i.get("command")));
            }
            let kind = if FILE_INNER.contains(&inner.as_str()) {
                Kind::Files
            } else if SHELL_TOOLS.contains(&inner.as_str()) {
                Kind::Shell
            } else {
                Kind::Other
            };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        if kinds.len() == 1 && kinds[0] == Kind::Files {
            return ToolCallClass {
                cat: BucketID::Files,
                label: if path.is_empty() {
                    "execute".into()
                } else {
                    path
                },
                is_cm: false,
            };
        }
        if kinds.len() == 1 && kinds[0] == Kind::Shell {
            let label = compact(&cmd, 48);
            return ToolCallClass {
                cat: BucketID::Shell,
                label: if label.is_empty() {
                    "shell".into()
                } else {
                    label
                },
                is_cm: false,
            };
        }
        return ToolCallClass {
            cat: BucketID::Codemode,
            label: if tool.is_empty() {
                "execute".into()
            } else {
                format!("execute ({tool})")
            },
            is_cm: true,
        };
    }
    if name == "skill" {
        let label = str_field(inp.and_then(|i| i.get("id")));
        return ToolCallClass {
            cat: BucketID::Skills,
            label: if label.is_empty() {
                "skill".into()
            } else {
                label
            },
            is_cm: false,
        };
    }
    if name == "subagent" || name == "task" {
        let label = compact(&str_field(inp.and_then(|i| i.get("description"))), 48);
        return ToolCallClass {
            cat: BucketID::Agents,
            label: if label.is_empty() { name.into() } else { label },
            is_cm: false,
        };
    }
    if FILE_DIRECT.contains(&name) {
        let mut label = str_field(inp.and_then(|i| i.get("path")));
        if label.is_empty() {
            label = str_field(inp.and_then(|i| i.get("filePath")));
        }
        if label.is_empty() {
            label = str_field(inp.and_then(|i| i.get("pattern")));
        }
        return ToolCallClass {
            cat: BucketID::Files,
            label: if label.is_empty() { name.into() } else { label },
            is_cm: false,
        };
    }
    if SHELL_TOOLS.contains(&name) {
        let label = compact(&str_field(inp.and_then(|i| i.get("command"))), 48);
        return ToolCallClass {
            cat: BucketID::Shell,
            label: if label.is_empty() {
                "shell".into()
            } else {
                label
            },
            is_cm: false,
        };
    }
    ToolCallClass {
        cat: BucketID::Codemode,
        label: name.into(),
        is_cm: true,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticSlice {
    pub cat: BucketID,
    pub label: String,
    pub chars: i64,
    pub est: i64,
}

/// `text.split(/\n\n(?=Instructions from: )/)`: blank-line boundaries that precede an
/// "Instructions from: " line; the delimiter text stays at the head of the next block.
fn split_instruction_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\n\nInstructions from: ") {
        let cut = at + 2;
        blocks.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    blocks.push(rest);
    blocks
}

pub fn classify_synthetic(message: &Value, paths: &GlobalPaths) -> Vec<SyntheticSlice> {
    let text = str_field(message.get("text"));
    let description = str_field(message.get("description"));
    let metadata = message.get("metadata").filter(|v| v.is_object());
    let instr = metadata
        .and_then(|m| m.get("instruction"))
        .filter(|v| v.is_object());
    let files: Vec<String> = instr
        .and_then(|i| i.get("paths"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !files.is_empty() {
        let blocks: Vec<&str> = if files.len() > 1 {
            split_instruction_blocks(&text)
        } else {
            vec![&text]
        };
        let share = (((js_len(&text) as f64 / files.len() as f64) + 0.5).floor() as i64).max(1);
        return files
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let cat = if is_global_agents_path(file, paths) {
                    BucketID::AgentsGlobal
                } else {
                    BucketID::AgentsLocal
                };
                let chars = if blocks.len() == files.len() {
                    js_len(blocks[i]) as i64
                } else {
                    share
                };
                SyntheticSlice {
                    cat,
                    label: file.clone(),
                    chars,
                    est: estimate_tokens(chars, 4.0).max(1),
                }
            })
            .collect();
    }
    let src = str_field(metadata.and_then(|m| m.get("source")));
    let hit: Option<(BucketID, f64)> = match src.as_str() {
        "subagent" => Some((BucketID::Agents, 4.0)),
        "codemode" => Some((BucketID::Codemode, 3.5)),
        "shell" => Some((BucketID::Shell, 3.5)),
        _ => None,
    };
    let cat = hit.map(|h| h.0).unwrap_or(BucketID::Notices);
    let label = if !description.is_empty() {
        description
    } else if hit.is_some() {
        src.clone()
    } else if !src.is_empty() {
        format!("{src} notice")
    } else {
        "notice".into()
    };
    vec![SyntheticSlice {
        cat,
        label,
        chars: js_len(&text) as i64,
        est: estimate_tokens(js_len(&text) as i64, hit.map(|h| h.1).unwrap_or(4.0)),
    }]
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemSpan {
    pub source: String,
    pub cat: BucketID,
    pub chars: i64,
    pub est: i64,
}

/// Routes a durable `<system-update>` notice using `metadata.instructionSources`.
pub fn route_system_update(message: &Value) -> Vec<SystemSpan> {
    let text = str_field(message.get("text"));
    if text.is_empty() {
        return Vec::new();
    }
    let raw = message
        .get("metadata")
        .and_then(|m| m.get("instructionSources"));
    let source = raw
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find_map(|s| s.as_str().filter(|s| !s.is_empty())))
        .unwrap_or_default()
        .to_string();
    let cat = if source.is_empty() {
        BucketID::Notices
    } else {
        bucket_for_source(&source)
    };
    let n = js_len(&text) as i64;
    vec![SystemSpan {
        cat,
        source: source.clone(),
        chars: n,
        est: estimate_tokens(n, prompt_chars_per_token(&source)).max(1),
    }]
}

#[cfg(test)]
mod tests;
