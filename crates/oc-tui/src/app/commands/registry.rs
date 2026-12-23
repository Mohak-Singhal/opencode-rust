//! The command list in palette order, with slash names, aliases, and visibility.

use super::{Cmd, cmd};
use crate::app::App;
use crate::util::locale::titlecase;

impl App {
    /// Reachable commands in palette order (session route, prompt, frame, app).
    pub fn commands(&self) -> Vec<Cmd> {
        // Keymap returns feature-plugin commands ahead of app and route layers in the palette.
        let mut v: Vec<Cmd> = Vec::new();
        if self.builtin_active("opencode.diffs") {
            v.push(cmd("diff.open", "Open diff viewer", "VCS").slash("diff"));
        }
        if self.builtin_active("opencode.plugins") {
            v.push(cmd("plugins.list", "Plugins", "System").slash("plugins"));
        }
        if self.builtin_active("opencode.stats") {
            v.push(cmd("stats.open", "Usage statistics", "System").slash("stats"));
        }
        let in_session = self.session_id().is_some();
        let session = self.session();
        let has_revert = session.is_some_and(|s| s.revert.is_some());
        let tabs = self.config.tabs_enabled();
        // Registration order of the keymap layers: app, session route, prompt, session frame,
        // feature plugins. The palette groups by first appearance, keeping this order within groups.
        // App commands.
        v.push(cmd("command.palette.show", "Show command palette", "System").hidden());
        v.push(
            cmd("session.list", "Switch session", "Session")
                .slash("sessions")
                .aliases(&["resume", "continue"])
                .suggested(!self.store.sessions.is_empty()),
        );
        v.push(
            cmd("session.new", "New session", "Session")
                .slash("new")
                .suggested(in_session),
        );
        v.push(cmd("session.clear", "Clear session", "Session").slash("clear"));
        v.push(
            cmd("open.menu", "Open session or project", "Session")
                .slash("open")
                .aliases(&["projects", "project"]),
        );
        if tabs {
            v.push(cmd("session.tab.close", "Close tab", "Session"));
            v.push(cmd("session.tab.reopen", "Reopen closed tab", "Session"));
            v.push(cmd("session.tab.next", "Next tab", "Session").hidden());
            v.push(cmd("session.tab.previous", "Previous tab", "Session").hidden());
            for i in 1..=10 {
                v.push(
                    cmd(
                        &format!("session.tab.select.{i}"),
                        format!("Switch to tab {i}"),
                        "Session",
                    )
                    .hidden(),
                );
            }
        } else {
            for i in 1..=9 {
                v.push(
                    cmd(
                        &format!("session.quick_switch.{i}"),
                        format!("Switch to session in quick slot {i}"),
                        "Session",
                    )
                    .hidden(),
                );
            }
        }
        v.push(
            cmd("model.list", "Switch model", "Agent")
                .slash("models")
                .suggested(true),
        );
        v.push(cmd("model.cycle_recent", "Model cycle", "Agent").hidden());
        v.push(cmd("model.cycle_recent_reverse", "Model cycle reverse", "Agent").hidden());
        v.push(cmd("model.cycle_favorite", "Favorite cycle", "Agent").hidden());
        v.push(
            cmd(
                "model.cycle_favorite_reverse",
                "Favorite cycle reverse",
                "Agent",
            )
            .hidden(),
        );
        v.push(cmd("agent.list", "Switch agent", "Agent").slash("agents"));
        v.push(cmd("usage.show", "View usage", "Agent").slash("usage"));
        v.push(cmd("mcp.list", "MCP servers", "Agent").slash("mcps"));
        v.push(cmd("agent.cycle", "Agent cycle", "Agent").hidden());
        v.push(cmd("variant.cycle", "Variant cycle", "Agent"));
        let has_variants = self
            .current_model_info()
            .is_some_and(|m| !m.variants.is_empty());
        let mut variant = cmd("variant.list", "Switch model variant", "Agent")
            .slash("variants")
            .aliases(&["thinking", "effort"]);
        variant.palette = has_variants;
        v.push(variant);
        if !self.model_speeds().is_empty() {
            v.push(cmd("speed.cycle", "Cycle model speed", "Agent").hidden());
            let speed = cmd("speed.list", "Switch model speed", "Agent")
                .slash("speed")
                .aliases(&["fast"])
                .args();
            v.push(speed);
        }
        v.push(cmd("agent.cycle.reverse", "Agent cycle reverse", "Agent").hidden());
        let connected = self.has_connected_provider();
        v.push(
            cmd("provider.connect", "Connect an integration", "Integration")
                .slash("connect")
                .aliases(&["login", "auth"])
                .suggested(!connected),
        );
        v.push(
            cmd("opencode.settings", "Open settings", "System")
                .slash("settings")
                .suggested(true),
        );
        v.push(cmd("opencode.status", "View status", "System").slash("status"));
        if self.opts.updater.is_some() {
            v.push(cmd("opencode.update", "Update opencode-rs", "System").slash("update"));
        }
        v.push(
            cmd("server.pair", "Pair device", "System")
                .slash("pair")
                .aliases(&["web"]),
        );
        if self.opts.service.is_some() {
            v.push(cmd("service.restart", "Restart service", "System").slash("restart"));
        }
        v.push(cmd("location.reload", "Reload configuration", "System").slash("reload"));
        v.push(cmd("opencode.debug", "View debug info", "System").slash("debug"));
        v.push(cmd("theme.switch", "Switch theme", "System").slash("themes"));
        let mode = self.themes.effective_mode();
        v.push(
            cmd(
                "theme.switch_mode",
                if mode == crate::theme::Mode::Dark {
                    "Switch to light mode"
                } else {
                    "Switch to dark mode"
                },
                "System",
            )
            .hidden(),
        );
        v.push(
            cmd(
                "theme.mode.lock",
                if self.themes.lock.is_some() {
                    "Unlock theme mode"
                } else {
                    "Lock theme mode"
                },
                "System",
            )
            .hidden(),
        );
        v.push(cmd("help.show", "Help", "System").slash("help"));
        v.push(cmd("docs.open", "Open docs", "System"));
        v.push(
            cmd("app.exit", "Exit the app", "System")
                .slash("exit")
                .aliases(&["quit", "q"]),
        );
        v.push(cmd("app.console", "Toggle console", "System"));
        if !cfg!(windows) {
            v.push(cmd("terminal.suspend", "Suspend terminal", "System").hidden());
        }
        v.push(
            cmd(
                "terminal.title.toggle",
                if self.config.terminal_title() {
                    "Disable terminal title"
                } else {
                    "Enable terminal title"
                },
                "System",
            )
            .hidden(),
        );
        v.push(
            cmd(
                "app.toggle.animations",
                if self.config.animations() {
                    "Disable animations"
                } else {
                    "Enable animations"
                },
                "System",
            )
            .hidden(),
        );
        v.push(
            cmd(
                "app.toggle.file_context",
                if self.config.prompt_editor() {
                    "Disable file context"
                } else {
                    "Enable file context"
                },
                "System",
            )
            .hidden(),
        );
        v.push(
            cmd(
                "app.toggle.diffwrap",
                if self.config.diffs_wrap() != "none" {
                    "Disable diff wrapping"
                } else {
                    "Enable diff wrapping"
                },
                "System",
            )
            .hidden(),
        );
        v.push(
            cmd(
                "app.toggle.paste_summary",
                if self.config.prompt_paste() != "full" {
                    "Disable paste summary"
                } else {
                    "Enable paste summary"
                },
                "System",
            )
            .hidden(),
        );
        if in_session {
            v.push(
                cmd("session.rename", "Rename session", "Session")
                    .slash("rename")
                    .args(),
            );
            v.push(cmd("session.timeline", "Jump to message", "Session").slash("timeline"));
            v.push(cmd("session.fork", "Fork session", "Session").slash("fork"));
            v.push(cmd("session.compact", "Compact session", "Session").slash("compact"));
            v.push(cmd("session.undo", "Undo previous message", "Session").slash("undo"));
            if has_revert {
                v.push(cmd("session.redo", "Redo", "Session").slash("redo"));
            }
            let thinking = if self.config.thinking() == "show" {
                "Collapse thinking"
            } else {
                "Expand thinking"
            };
            v.push(cmd("session.toggle.thinking", thinking, "Session").hidden());
            v.push(
                cmd(
                    "session.toggle.scrollbar",
                    "Toggle session scrollbar",
                    "Session",
                )
                .hidden(),
            );
            let grouping = if self.config.grouping() == "none" {
                "Group related tool calls"
            } else {
                "Show tool calls individually"
            };
            v.push(cmd("session.toggle.exploration_grouping", grouping, "Session").hidden());
            v.push(cmd(
                "session.verbosity.cycle",
                format!("Verbosity: {}", titlecase(self.config.verbosity())),
                "Session",
            ));
            v.push(
                cmd(
                    "session.messages_last_user",
                    "Jump to last user message",
                    "Session",
                )
                .hidden(),
            );
            v.push(cmd("session.message.next", "Next message", "Session").hidden());
            v.push(cmd("session.message.previous", "Previous message", "Session").hidden());
            v.push(cmd("session.message.user.next", "Next user message", "Session").hidden());
            v.push(
                cmd(
                    "session.message.user.previous",
                    "Previous user message",
                    "Session",
                )
                .hidden(),
            );
            v.push(cmd("messages.copy", "Copy last assistant message", "Session").slash("copy"));
            v.push(cmd("session.copy.id", "Copy session ID", "Session"));
            v.push(cmd("session.copy", "Copy session transcript", "Session"));
            v.push(cmd("session.export", "Export session transcript", "Session").slash("export"));
            v.push(cmd("session.background", "Background blocking tools", "Session").hidden());
            v.push(cmd(
                "session.child.first",
                "Toggle subagent picker",
                "Session",
            ));
            if !self.queued_prompts().is_empty() {
                v.push(cmd(
                    "session.queued_prompts",
                    "View queued prompts",
                    "Prompt",
                ));
            }
            if session.is_some_and(|s| s.parent_id.is_some()) {
                v.push(cmd("session.parent", "Go to parent session", "Session").hidden());
            }
            v.push(cmd("session.page.up", "Page up", "Session").hidden());
            v.push(cmd("session.page.down", "Page down", "Session").hidden());
            v.push(cmd("session.line.up", "Line up", "Session").hidden());
            v.push(cmd("session.line.down", "Line down", "Session").hidden());
            v.push(cmd("session.half.page.up", "Half page up", "Session").hidden());
            v.push(cmd("session.half.page.down", "Half page down", "Session").hidden());
            v.push(cmd("session.first", "First message", "Session").hidden());
            v.push(cmd("session.last", "Last message", "Session").hidden());
        }
        // Prompt commands.
        v.push(cmd("prompt.clear", "Clear prompt", "Prompt").hidden());
        v.push(cmd("prompt.submit", "Submit prompt", "Prompt").hidden());
        v.push(cmd("prompt.queue", "Queue prompt", "Prompt"));
        v.push(cmd("prompt.paste", "Paste", "Prompt").hidden());
        if self.running() {
            v.push(cmd("session.interrupt", "Interrupt session", "Session").hidden());
        }
        v.push(cmd("prompt.editor", "Open editor", "Session").slash("editor"));
        v.push(cmd("prompt.skills", "Skills", "Prompt").slash("skills"));
        v.push(cmd("session.move", "Manage workspaces", "Session").slash("worktrees"));
        v.push(cmd("automations.list", "Automations", "System").slash("automations"));
        v.push(cmd("workspace.directory", "Working directory", "Session"));
        if !self.editor.is_empty() {
            v.push(cmd("prompt.stash", "Stash prompt", "Prompt"));
        }
        if !self.stash.entries.is_empty() {
            v.push(cmd("prompt.stash.pop", "Stash pop", "Prompt"));
            v.push(cmd("prompt.stash.list", "Stash list", "Prompt"));
        }
        v.push(Cmd {
            id: "session.cd".into(),
            title: "Change working directory".into(),
            group: "",
            slash: Some("cd"),
            args: true,
            palette: false,
            ..Default::default()
        });
        // Session frame.
        if in_session {
            let open = self.sidebar_visible();
            v.push(cmd(
                "session.sidebar.toggle",
                if open { "Hide sidebar" } else { "Show sidebar" },
                "Session",
            ));
            v.push(cmd(
                "session.tabs.toggle",
                if self.tabs_hidden {
                    "Show tabs"
                } else {
                    "Hide tabs"
                },
                "Session",
            ));
            let right = self.terminal_visible().is_some() && self.active_panel().is_none();
            if right || self.active_panel().is_some() {
                v.push(Cmd {
                    id: "pane.focus.left".into(),
                    title: "Focus session pane".into(),
                    ..Default::default()
                });
                v.push(Cmd {
                    id: "pane.focus.right".into(),
                    title: "Focus right pane".into(),
                    ..Default::default()
                });
            }
            if self.terminals_available {
                v.push(cmd(
                    "terminal.toggle",
                    if right {
                        "Hide terminal pane"
                    } else {
                        "Show terminal pane"
                    },
                    "Session",
                ));
                v.push(cmd("terminal.select", "Select terminal", "Session"));
                if right {
                    v.push(cmd("terminal.close", "Close terminal pane", "Session"));
                }
                v.push(cmd("session.terminal", "New terminal", "Session").slash("terminal"));
            }
        }
        // Plugins (built-in).
        if self.builtin_active("opencode.btw") {
            v.push(Cmd {
                description: Some(
                    "One-shot answer from the session's context without adding to the conversation"
                        .into(),
                ),
                ..cmd("session.aside", "Ask a side question", "Session")
                    .slash("btw")
                    .args()
            });
        }
        v
    }
}
