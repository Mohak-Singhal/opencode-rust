//! Selection and catalog event subscription (`acp/sessions.ts`, `acp/catalog.ts`).

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};

use super::Agent;
use super::protocol::{Selection, available_commands, config_options, fs_resolve, s};

pub(super) async fn watch_events(agent: Arc<Agent>) {
    let Ok(mut stream) = agent.client.subscribe().await else {
        tracing::warn!("ACP selection event stream failed");
        return;
    };
    while let Some(Ok(event)) = stream.next().await {
        let ty = s(&event, "type").to_string();
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        match ty.as_str() {
            "session.model.selected" | "session.agent.selected" => {
                let sid = s(&data, "sessionID").to_string();
                let before = {
                    let mut sessions = agent.sessions.lock();
                    let Some(a) = sessions.get_mut(&sid) else {
                        continue;
                    };
                    let before = (a.cwd.clone(), a.selection.clone());
                    if ty == "session.model.selected" {
                        a.selection.model = data.get("model").cloned();
                    } else {
                        a.selection.mode =
                            data.get("agent").and_then(Value::as_str).map(String::from);
                    }
                    (before, a.selection.clone())
                };
                let ((cwd, old), new) = before;
                if let Ok(catalog) = agent.catalog(&cwd).await {
                    let (a, b) = (
                        config_options(&catalog, &old),
                        config_options(&catalog, &new),
                    );
                    if a != b {
                        agent.conn.update(
                            &sid,
                            json!({"sessionUpdate": "config_option_update", "configOptions": b}),
                        );
                    }
                }
            }
            "model.updated" | "agent.updated" | "command.updated" => {
                let dir = event
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(fs_resolve);
                let attached: Vec<(String, String, Selection)> = agent
                    .sessions
                    .lock()
                    .iter()
                    .map(|(id, a)| (id.clone(), a.cwd.clone(), a.selection.clone()))
                    .collect();
                let cwds: HashSet<String> = attached
                    .iter()
                    .map(|(_, c, _)| c.clone())
                    .filter(|c| dir.as_ref().is_none_or(|d| fs_resolve(c) == *d))
                    .collect();
                for cwd in cwds {
                    let previous = agent.catalogs.lock().await.get(&fs_resolve(&cwd)).cloned();
                    let Ok(next) = agent.reload(&cwd).await else {
                        continue;
                    };
                    let Some(previous) = previous else { continue };
                    for (id, c, sel) in attached.iter().filter(|(_, c, _)| *c == cwd) {
                        let _ = c;
                        let (a, b) = (config_options(&previous, sel), config_options(&next, sel));
                        if a != b {
                            agent.conn.update(id, json!({"sessionUpdate": "config_option_update", "configOptions": b}));
                        }
                        if previous.commands != next.commands {
                            agent.conn.update(id, json!({"sessionUpdate": "available_commands_update", "availableCommands": available_commands(&next)}));
                        }
                    }
                }
            }
            "location.shutdown" => {
                let directory = event.pointer("/location/directory").and_then(Value::as_str);
                agent.location_shutdown(directory);
            }
            "session.renamed" | super::goal_events::GOAL_CHANGED => {
                let sid = s(&data, "sessionID").to_string();
                if !agent.sessions.lock().contains_key(&sid) {
                    continue;
                }
                if let Some(update) = super::goal_events::info_update(&ty, &data) {
                    agent.conn.update(&sid, update);
                }
            }
            _ => {}
        }
    }
}
