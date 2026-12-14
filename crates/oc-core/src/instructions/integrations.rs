//! Instruction sources for machines, session context entries, the selected agent and MCP servers.

use serde_json::Value;

use super::{Read, Source, diff_by_key, locale_compare};

/// `MachineInstructions` (2.4.1 `machine/instructions.ts`): the machines a tool path can name, behind the `machines`
/// flag. opencode-rs has no machines (it answers the machine routes as a release build with the flag off), so the source always
/// reads `removed` and adds nothing to a prompt. It still renders what upstream stored, so a session an upstream server
/// with machines on listed them in replays the same text, and is told once that they are gone.
pub fn machine_source() -> Source {
    machine_source_for(None)
}

pub fn machine_source_for(names: Option<Vec<String>>) -> Source {
    fn render(names: &[String]) -> String {
        let first = names.first().map(String::as_str).unwrap_or("undefined");
        [
            format!("Other machines are available: {}.", names.join(", ")),
            format!(
                "Name one in a path, as in {first}:/work/file, for the read, write, edit and patch tools, and as the shell tool's workdir to run a command there. A machine path is absolute or starts with ~/ for that machine's home. grep and glob cannot search another machine; run a search command there with the shell tool instead. A machine may be offline; the tool says so when it is."
            ),
        ]
        .join("\n")
    }
    let read = match names {
        Some(list) if !list.is_empty() => Read::Value(
            serde_json::to_value(list)
                .expect("serializing a plain derived type to JSON cannot fail"),
        ),
        _ => Read::Removed,
    };
    let decode = |v: &Value| serde_json::from_value::<Vec<String>>(v.clone()).ok();
    Source {
        key: "core/machines".into(),
        read,
        initial: Box::new(move |v| decode(v).map(|names| render(&names))),
        changed: Box::new(move |p, c| {
            let current = decode(c)?;
            let Some(previous) = decode(p) else {
                return Some(render(&current));
            };
            let (added, removed, _) = diff_by_key(&previous, &current, |n| n.clone(), |_, _| false);
            if added.is_empty() && removed.is_empty() {
                return Some(format!(
                    "The available machines have changed. This list supersedes the previous available machines list.\n{}",
                    render(&current)
                ));
            }
            let mut lines = Vec::new();
            if !added.is_empty() {
                lines.push(
                    "New machines are available in addition to those previously listed:"
                        .to_string(),
                );
                lines.push(
                    added
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            if !removed.is_empty() {
                lines.push(format!(
                    "The following machines are no longer available and must not be used: {}.",
                    removed
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            Some(lines.join("\n"))
        }),
        removed: Box::new(move |p| {
            decode(p).map(|_| "Other machines are no longer available. Do not use any previously listed machine.".into())
        }),
    }
}

fn js_stringify_pretty(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other)
            .expect("serializing a plain derived type to JSON cannot fail"),
    }
}

/// Session context entry source `api/{key}`; `value = None` is a tombstone.
pub fn entry_source(key: &str, value: Option<Value>) -> Source {
    let k = key.to_string();
    let (k1, k2, k3) = (k.clone(), k.clone(), k.clone());
    Source {
        key: format!("api/{key}"),
        read: match value {
            Some(v) => Read::Value(v),
            None => Read::Removed,
        },
        initial: Box::new(move |v| {
            Some(format!(
                "<context key=\"{k1}\">\n{}\n</context>",
                js_stringify_pretty(v)
            ))
        }),
        changed: Box::new(move |_, v| {
            Some(format!(
                "The context under \"{k2}\" changed and supersedes the previous value:\n<context key=\"{k2}\">\n{}\n</context>",
                js_stringify_pretty(v)
            ))
        }),
        removed: Box::new(move |_| {
            Some(format!(
                "The context under \"{k3}\" no longer applies. Disregard it."
            ))
        }),
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AgentSelected {
    id: String,
    active: String,
    inactive: String,
    changed: String,
}

/// `AgentInstructions.make`: one `core/agent` source for the selected agent.
pub fn agent_source(agent: &crate::agent::Agent) -> Source {
    use crate::agent::Instructions;
    let selected = match &agent.instructions {
        None => None,
        Some(Instructions::Selection {
            selected,
            unselected,
        }) => Some(AgentSelected {
            id: agent.id.clone(),
            active: selected.clone(),
            inactive: unselected.clone(),
            changed: selected.clone(),
        }),
        // TypeScript `if (!agent.instructions)` treats the empty string like absent instructions.
        Some(Instructions::Text(text)) if text.is_empty() => None,
        Some(Instructions::Text(text)) => Some(AgentSelected {
            id: agent.id.clone(),
            active: format!(
                "You are the {} agent. Follow these instructions while you are the {} agent:\n\n{}",
                agent.name, agent.name, text
            ),
            changed: format!(
                "Your instructions as the {} agent changed. These replace the previous ones:\n\n{}",
                agent.name, text
            ),
            inactive: format!(
                "You are no longer the {} agent. Stop following the instructions you were given as the {} agent. Keep following anything the user asked for.",
                agent.name, agent.name
            ),
        }),
    };
    let decode = |v: &Value| serde_json::from_value::<AgentSelected>(v.clone()).ok();
    Source {
        key: "core/agent".into(),
        read: selected
            .map(|v| {
                Read::Value(
                    serde_json::to_value(v)
                        .expect("serializing a plain derived type to JSON cannot fail"),
                )
            })
            .unwrap_or(Read::Removed),
        initial: Box::new(move |v| decode(v).map(|x| x.active)),
        changed: Box::new(move |previous, current| {
            let previous = decode(previous)?;
            let current = decode(current)?;
            if previous.id != current.id {
                return Some(format!("{}\n\n{}", previous.inactive, current.active));
            }
            if previous.active == current.active {
                return None;
            }
            Some(current.changed)
        }),
        removed: Box::new(move |previous| decode(previous).map(|x| x.inactive)),
    }
}

/// The MCP servers whose instructions this session sees (`McpInstructions.load`): a server is listed when the
/// session can reach at least one of its tools. Without `execute`, Code Mode server tools are exposed directly, so
/// such a server is listed as a direct one.
pub fn mcp_summaries(
    instructions: Vec<(String, String)>,
    tools: &[oc_mcp::types::Tool],
    permissions: &[oc_schema::PermissionRule],
) -> Vec<oc_mcp::naming::InstructionSummary> {
    use crate::permission::evaluate;
    let can_execute = evaluate("execute", "*", permissions).effect != oc_schema::Effect::Deny;
    instructions
        .into_iter()
        .filter_map(|(server, text)| {
            let owned: Vec<_> = tools.iter().filter(|t| t.server == server).collect();
            let codemode = can_execute && owned.first().is_none_or(|t| t.codemode != Some(false));
            let visible = owned.iter().any(|t| {
                evaluate(&t.prefixed_name(), "*", permissions).effect != oc_schema::Effect::Deny
            });
            visible.then_some(oc_mcp::naming::InstructionSummary {
                server,
                instructions: text,
                codemode,
            })
        })
        .collect()
}

/// `core/mcp-guidance` (`core/mcp/instructions.ts`).
pub fn mcp_source(mut servers: Vec<oc_mcp::naming::InstructionSummary>) -> Source {
    servers.sort_by(|a, b| locale_compare(&a.server, &b.server));
    #[derive(serde::Serialize, serde::Deserialize)]
    struct S {
        server: String,
        instructions: String,
        codemode: bool,
    }
    let to = |v: &Value| -> Option<Vec<oc_mcp::naming::InstructionSummary>> {
        let items: Vec<S> = serde_json::from_value(v.clone()).ok()?;
        Some(
            items
                .into_iter()
                .map(|s| oc_mcp::naming::InstructionSummary {
                    server: s.server,
                    instructions: s.instructions,
                    codemode: s.codemode,
                })
                .collect(),
        )
    };
    let read = if servers.is_empty() {
        Read::Removed
    } else {
        Read::Value(
            serde_json::to_value(
                servers
                    .iter()
                    .map(|s| S {
                        server: s.server.clone(),
                        instructions: s.instructions.clone(),
                        codemode: s.codemode,
                    })
                    .collect::<Vec<_>>(),
            )
            .expect("serializing a plain derived type to JSON cannot fail"),
        )
    };
    Source {
        key: "core/mcp-guidance".into(),
        read,
        initial: Box::new(move |v| to(v).map(|s| oc_mcp::naming::render_instructions(&s))),
        changed: Box::new(move |p, c| {
            let cur = to(c)?;
            Some(match to(p) {
                Some(prev) => oc_mcp::naming::render_instructions_update(&prev, &cur),
                None => oc_mcp::naming::render_instructions(&cur),
            })
        }),
        removed: Box::new(|_| Some("MCP server instructions are no longer available.".into())),
    }
}
