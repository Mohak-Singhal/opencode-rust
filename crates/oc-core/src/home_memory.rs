//! OpenCode 2.4.2 `opencode.home-memory`: the home-folder long-term workspace and daily maintenance.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use oc_config::fold::ReferenceSource;
use oc_schema::Message;
use oc_schema::event::Delivery;
use oc_schema::message::AssistantContent;
use oc_schema::types::LocationRef;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::App;
use crate::location::Location;
use crate::reference::Info;

pub const PLUGIN_ID: &str = "opencode.home-memory";
const DAY: u64 = 24 * 60 * 60 * 1000;
const MESSAGE_LIMIT: usize = 4_000;
const SESSION_LIMIT: usize = 40_000;
const TOTAL_LIMIT: usize = 200_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    last: u64,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub directory: PathBuf,
    pub skills: Option<PathBuf>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn same_path(a: &Path, b: &Path) -> bool {
    let a = oc_util::fs::canonicalize(a).unwrap_or_else(|_| oc_util::variable::normalize(a));
    let b = oc_util::fs::canonicalize(b).unwrap_or_else(|_| oc_util::variable::normalize(b));
    a == b
}

/// Feature/location gate from `HomeMemoryPlugin`: flag on and the Location is exactly the user's home folder.
pub fn layout(location: &Location, global: &oc_util::Global) -> Option<Layout> {
    if !oc_config::flag::enabled(&location.entries, "home_memory")
        || !same_path(&location.directory, &global.home)
    {
        return None;
    }
    let directory = global.data.join("memory").join(&location.project.id);
    let skills = oc_config::flag::enabled(&location.entries, "project_overlay").then(|| {
        global
            .config
            .join("project")
            .join(&location.project.id)
            .join("skills")
    });
    Some(Layout { directory, skills })
}

pub fn ensure(layout: &Layout) -> std::io::Result<()> {
    for name in ["memory", "docs", "scripts"] {
        std::fs::create_dir_all(layout.directory.join(name))?;
    }
    if let Some(skills) = &layout.skills {
        std::fs::create_dir_all(skills)?;
    }
    Ok(())
}

pub fn description(layout: &Layout) -> String {
    let mut lines = vec![
        "Your own long-term workspace for helping this user across sessions. It persists between conversations and nothing in it is loaded automatically, so look here before asking the user something they may have told you before, and before redoing work.".to_string(),
        format!("- {}: what you know about the user and want to remember: preferences, people, accounts, decisions, corrections they gave you.", layout.directory.join("memory").display()),
        format!("- {}: documents you write or manage for the user.", layout.directory.join("docs").display()),
        format!("- {}: reusable scripts you build for recurring tasks.", layout.directory.join("scripts").display()),
    ];
    if let Some(skills) = &layout.skills {
        lines.push(format!(
            "- {}: skills you write for the user's recurring workflows, one per {} in the standard SKILL.md format. They load automatically as available skills whenever the user works in their home folder.",
            skills.display(),
            skills.join("<name>").join("SKILL.md").display()
        ));
    }
    lines.push("Read, write, reorganize and delete anything in it whenever it helps. Keep files small and well named so grep finds them. Don't use it for throwaway scratch work.".into());
    lines.join("\n")
}

/// The built-in reference contribution. External plugins may edit/remove this and config references override it.
pub fn reference(location: &Location, global: &oc_util::Global) -> Option<Info> {
    let layout = layout(location, global)?;
    if let Err(error) = ensure(&layout) {
        tracing::warn!(%error, "failed to create home memory folders");
    }
    let description = description(&layout);
    Some(Info {
        name: "memory".into(),
        source: ReferenceSource::Local {
            path: layout.directory.clone(),
            description: Some(description.clone()),
            hidden: None,
        },
        description: Some(description),
        hidden: None,
        path: layout.directory.display().to_string(),
    })
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn cut(value: &str) -> String {
    if utf16_len(value) <= MESSAGE_LIMIT {
        return value.to_string();
    }
    let mut units = 0usize;
    let mut end = 0usize;
    for (i, ch) in value.char_indices() {
        let n = ch.len_utf16();
        if units + n > MESSAGE_LIMIT {
            break;
        }
        units += n;
        end = i + ch.len_utf8();
    }
    format!("{} [cut]", &value[..end])
}

fn suffix_utf16(value: &str, limit: usize) -> String {
    if utf16_len(value) <= limit {
        return value.to_string();
    }
    let mut units = 0usize;
    let mut start = value.len();
    for (i, ch) in value.char_indices().rev() {
        let n = ch.len_utf16();
        if units + n > limit {
            break;
        }
        units += n;
        start = i;
    }
    value[start..].to_string()
}

fn title_attr(title: &str) -> String {
    title.replace('"', "'")
}

/// `transcript(title, messages)`: only user and assistant text, with the upstream limits.
pub fn transcript(title: &str, messages: &[Message]) -> String {
    let mut lines = Vec::new();
    let mut has_user = false;
    for message in messages {
        match message {
            Message::User { text, .. } => {
                has_user = true;
                lines.push(format!("user: {}", cut(text)));
            }
            Message::Assistant(assistant) => {
                let text = assistant
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        AssistantContent::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                if !text.is_empty() {
                    lines.push(format!("assistant: {}", cut(&text)));
                }
            }
            _ => {}
        }
    }
    if !has_user {
        return String::new();
    }
    let body = suffix_utf16(&lines.join("\n"), SESSION_LIMIT);
    format!(
        "<conversation title=\"{}\">\n{}\n</conversation>",
        title_attr(title),
        body
    )
}

pub fn maintenance(layout: &Layout, transcripts: &str) -> String {
    let directory = layout.directory.display();
    let skills_intro = layout.skills.as_ref().map(|skills| {
        format!(", plus the skills you wrote for the user in {}, one per <name>/SKILL.md, which load automatically", skills.display())
    }).unwrap_or_default();
    let fourth = layout.skills.as_ref().map(|_| "\n4. Keep skills accurate and working: fix steps, paths and commands that changed, and turn recurring workflows into skills.").unwrap_or("");
    let scope = layout
        .skills
        .as_ref()
        .map(|skills| format!(" and {}", skills.display()))
        .unwrap_or_default();
    format!(
        "Daily memory maintenance. Nobody is watching; don't ask questions.\n\nYour workspace is {directory}, with memory/, docs/ and scripts/ folders{skills_intro}. Below are the conversations the user had in their home folder since the last run (user and assistant text only, long messages cut).\n\n1. Pick up anything worth remembering that isn't saved yet: preferences, facts about the user and the people and things in their life, decisions, corrections, recurring tasks. Skip one-off details and anything already saved.\n2. Update what changed and delete what's stale or wrong.\n3. Reorganize: merge duplicates, split files that grew too big, rename unclear files, keep the layout easy to grep.{fourth}\n\nWork only inside {directory}{scope}. Finish with a short summary of what you added, changed and removed.\n\n<conversations>\n{transcripts}\n</conversations>"
    )
}

fn storage_key(project_id: &str) -> String {
    format!(
        "{}state/{project_id}",
        oc_plugin::storage::namespace(PLUGIN_ID)
    )
}

fn collect(
    app: &App,
    directory: &str,
    since: u64,
    exclude: Option<&str>,
) -> anyhow::Result<String> {
    let ids: Vec<String> = app.db.with(|c| {
        let mut statement = c.prepare(
            "SELECT id FROM session_v2 WHERE directory = ?1 AND parent_id IS NULL AND time_updated > ?2 ORDER BY time_updated DESC, id DESC LIMIT 100",
        )?;
        statement.query_map(rusqlite::params![directory, since as i64], |r| r.get(0))?.collect()
    })?;
    let mut all = String::new();
    for id in ids {
        if exclude == Some(id.as_str()) {
            continue;
        }
        let Some(session) = app.db.session_get(&id)? else {
            continue;
        };
        let messages = match crate::history::load(&app.db, &id, crate::history::Boundary::Latest) {
            Ok(messages) => messages,
            Err(error) => {
                tracing::debug!(session = %id, %error, "home memory skipped unreadable session context");
                continue;
            }
        };
        let section = transcript(session.title.as_deref().unwrap_or(&session.id), &messages);
        if section.is_empty() {
            continue;
        }
        // Upstream compares `all.length + section.length`, then appends two newlines.
        if utf16_len(&all) + utf16_len(&section) > TOTAL_LIMIT {
            continue;
        }
        all.push_str(&section);
        all.push_str("\n\n");
    }
    Ok(all.trim().to_string())
}

async fn maintenance_session(
    app: &App,
    location: &Location,
    existing: Option<&str>,
) -> anyhow::Result<String> {
    if let Some(id) = existing {
        if let Ok(session) = app.sessions.get(id) {
            if session.time.archived.is_none() {
                app.sessions.archive(id)?;
            }
            return Ok(session.id);
        }
    }
    let created = app
        .sessions
        .create(crate::session::CreateInput {
            location: Some(LocationRef {
                directory: location.directory.display().to_string(),
                workspace_id: None,
            }),
            title: Some("Memory maintenance".into()),
            ..Default::default()
        })
        .await?;
    app.sessions.archive(&created.id)?;
    Ok(created.id)
}

/// One upstream `tick`. Kept public for deterministic tests and certification; the location task calls it hourly.
pub async fn tick(app: &Arc<App>, location: &Arc<Location>, now: u64) -> anyhow::Result<()> {
    let Some(layout) = layout(location, &app.global) else {
        return Ok(());
    };
    ensure(&layout)?;
    let key = storage_key(&location.project.id);
    let state = app
        .db
        .kv_get(&key)
        .and_then(|v| Ok(v.and_then(|v| serde_json::from_value::<State>(v).ok())))?;
    let Some(state) = state else {
        app.db.kv_set(&key, &json!({ "last": now }))?;
        return Ok(());
    };
    if now.saturating_sub(state.last) < DAY {
        return Ok(());
    }
    let transcripts = collect(
        app,
        &location.directory.display().to_string(),
        state.last,
        state.session.as_deref(),
    )?;
    if transcripts.is_empty() {
        app.db
            .kv_set(&key, &serde_json::to_value(State { last: now, ..state })?)?;
        return Ok(());
    }
    let session = maintenance_session(app, location, state.session.as_deref()).await?;
    app.db.kv_set(
        &key,
        &serde_json::to_value(State {
            session: Some(session.clone()),
            last: now,
        })?,
    )?;
    app.sessions
        .prompt(
            &session,
            crate::session::PromptInput {
                text: maintenance(&layout, &transcripts),
                delivery: Some(Delivery::Queue),
                ..Default::default()
            },
        )
        .await?;
    if let Some(coordinator) = app.coordinator.get() {
        coordinator.wake(&session, crate::inbox::Scope::Input);
    }
    Ok(())
}

/// Immediate tick followed by the upstream one-hour cadence. Errors are isolated to this plugin task.
pub async fn run(app: Arc<App>, location: Arc<Location>) {
    loop {
        if let Err(error) = tick(&app, &location, now_ms()).await {
            tracing::warn!(%error, "home memory maintenance failed");
        }
        tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_schema::message::{Assistant, AssistantTime, Created};

    #[test]
    fn description_and_maintenance_match_upstream_wording() {
        let layout = Layout {
            directory: PathBuf::from("/data/memory/p1"),
            skills: Some(PathBuf::from("/config/project/p1/skills")),
        };
        let d = description(&layout);
        assert!(
            d.starts_with("Your own long-term workspace for helping this user across sessions.")
        );
        assert!(d.contains("/data/memory/p1/memory"));
        assert!(d.contains("/config/project/p1/skills/<name>/SKILL.md"));
        let m = maintenance(
            &layout,
            "<conversation title=\"x\">\nuser: hi\n</conversation>",
        );
        assert!(
            m.starts_with("Daily memory maintenance. Nobody is watching; don't ask questions.")
        );
        assert!(m.contains("4. Keep skills accurate and working"));
        assert!(m.ends_with("</conversations>"));
    }

    #[test]
    fn transcript_keeps_only_user_and_assistant_text() {
        let messages = vec![
            Message::User {
                id: "u".into(),
                metadata: None,
                time: Created { created: 1 },
                text: "hello".into(),
                files: None,
                agents: None,
                skills: None,
            },
            Message::Assistant(Box::new(Assistant {
                id: "a".into(),
                metadata: None,
                time: AssistantTime {
                    created: 2,
                    ..Default::default()
                },
                agent: "build".into(),
                model: oc_schema::types::ModelRef {
                    id: "m".into(),
                    provider_id: "p".into(),
                    variant: None,
                },
                content: vec![AssistantContent::Text {
                    text: "world".into(),
                    native: None,
                }],
                snapshot: None,
                finish: None,
                raw_finish: None,
                native: None,
                cost: Some(0.0),
                tokens: Some(Default::default()),
                error: None,
                retry: None,
            })),
            Message::Synthetic {
                id: "s".into(),
                metadata: None,
                time: Created { created: 3 },
                text: "hidden".into(),
                description: None,
            },
        ];
        assert_eq!(
            transcript("A \"title\"", &messages),
            "<conversation title=\"A 'title'\">\nuser: hello\nassistant: world\n</conversation>"
        );
    }
}
