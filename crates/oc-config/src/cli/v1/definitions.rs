//! The ported v1 `TuiKeybind.Definitions` table (snake_case names), verbatim and in upstream
//! source order.

use crate::cli::keybind::{DefaultBinding, Definition, LEADER_DEFAULT};

/// v1 `TuiKeybind.Definitions` (snake_case names), in source order.
pub static V1_DEFINITIONS: &[Definition] = &[
    Definition {
        name: "leader",
        default: DefaultBinding::Str(LEADER_DEFAULT),
        description: "Leader key for keybind combinations",
    },
    Definition {
        name: "app_exit",
        default: DefaultBinding::Str("ctrl+c,ctrl+d,<leader>q"),
        description: "Exit the application",
    },
    Definition {
        name: "app_debug",
        default: DefaultBinding::Str("none"),
        description: "Toggle debug panel",
    },
    Definition {
        name: "app_console",
        default: DefaultBinding::Str("none"),
        description: "Toggle console",
    },
    Definition {
        name: "app_heap_snapshot",
        default: DefaultBinding::Str("none"),
        description: "Write heap snapshot",
    },
    Definition {
        name: "app_toggle_animations",
        default: DefaultBinding::Str("none"),
        description: "Toggle animations",
    },
    Definition {
        name: "app_toggle_file_context",
        default: DefaultBinding::Str("none"),
        description: "Toggle file context",
    },
    Definition {
        name: "app_toggle_diffwrap",
        default: DefaultBinding::Str("none"),
        description: "Toggle diff wrapping",
    },
    Definition {
        name: "app_toggle_paste_summary",
        default: DefaultBinding::Str("none"),
        description: "Toggle paste summary",
    },
    Definition {
        name: "command_list",
        default: DefaultBinding::Str("ctrl+p"),
        description: "List available commands",
    },
    Definition {
        name: "help_show",
        default: DefaultBinding::Str("none"),
        description: "Open help dialog",
    },
    Definition {
        name: "docs_open",
        default: DefaultBinding::Str("none"),
        description: "Open documentation",
    },
    Definition {
        name: "diff_open",
        default: DefaultBinding::Str("none"),
        description: "Open diff viewer",
    },
    Definition {
        name: "diff_close",
        default: DefaultBinding::Str("escape,q"),
        description: "Close diff viewer",
    },
    Definition {
        name: "diff_toggle",
        default: DefaultBinding::Str("enter,space"),
        description: "Toggle diff viewer item",
    },
    Definition {
        name: "diff_expand",
        default: DefaultBinding::Str("right"),
        description: "Expand diff viewer item",
    },
    Definition {
        name: "diff_expand_all",
        default: DefaultBinding::Str("E"),
        description: "Expand all diff viewer folders",
    },
    Definition {
        name: "diff_collapse",
        default: DefaultBinding::Str("left"),
        description: "Collapse diff viewer item",
    },
    Definition {
        name: "diff_switch_focus",
        default: DefaultBinding::Str("tab"),
        description: "Switch diff viewer focus",
    },
    Definition {
        name: "diff_next_hunk",
        default: DefaultBinding::Str("]"),
        description: "Jump to next diff hunk",
    },
    Definition {
        name: "diff_previous_hunk",
        default: DefaultBinding::Str("["),
        description: "Jump to previous diff hunk",
    },
    Definition {
        name: "diff_next_file",
        default: DefaultBinding::Str("n"),
        description: "Jump to next diff file",
    },
    Definition {
        name: "diff_previous_file",
        default: DefaultBinding::Str("p"),
        description: "Jump to previous diff file",
    },
    Definition {
        name: "diff_toggle_file_tree",
        default: DefaultBinding::Str("b"),
        description: "Toggle diff viewer file tree",
    },
    Definition {
        name: "diff_single_patch",
        default: DefaultBinding::Str("s"),
        description: "Toggle single patch view",
    },
    Definition {
        name: "diff_switch_source",
        default: DefaultBinding::Str("d"),
        description: "Switch diff viewer source",
    },
    Definition {
        name: "diff_toggle_view",
        default: DefaultBinding::Str("v"),
        description: "Toggle diff viewer split or unified view",
    },
    Definition {
        name: "diff_help",
        default: DefaultBinding::Str("?"),
        description: "Show more diff viewer shortcuts",
    },
    Definition {
        name: "editor_open",
        default: DefaultBinding::Str("<leader>e"),
        description: "Open external editor",
    },
    Definition {
        name: "theme_list",
        default: DefaultBinding::Str("<leader>t"),
        description: "List available themes",
    },
    Definition {
        name: "theme_switch_mode",
        default: DefaultBinding::Str("none"),
        description: "Switch between light and dark theme mode",
    },
    Definition {
        name: "theme_mode_lock",
        default: DefaultBinding::Str("none"),
        description: "Lock or unlock theme mode",
    },
    Definition {
        name: "sidebar_toggle",
        default: DefaultBinding::Str("<leader>b"),
        description: "Toggle sidebar",
    },
    Definition {
        name: "scrollbar_toggle",
        default: DefaultBinding::Str("none"),
        description: "Toggle session scrollbar",
    },
    Definition {
        name: "status_view",
        default: DefaultBinding::Str("<leader>s"),
        description: "View status",
    },
    Definition {
        name: "debug_view",
        default: DefaultBinding::Str("none"),
        description: "View debug info",
    },
    Definition {
        name: "session_export",
        default: DefaultBinding::Str("<leader>x"),
        description: "Export session to editor",
    },
    Definition {
        name: "session_copy",
        default: DefaultBinding::Str("none"),
        description: "Copy session transcript",
    },
    Definition {
        name: "session_move",
        default: DefaultBinding::Str("none"),
        description: "Move session",
    },
    Definition {
        name: "session_new",
        default: DefaultBinding::Str("<leader>n"),
        description: "Create a new session",
    },
    Definition {
        name: "session_list",
        default: DefaultBinding::Str("<leader>l"),
        description: "List all sessions",
    },
    Definition {
        name: "open_menu",
        default: DefaultBinding::Str("ctrl+o"),
        description: "Open recent sessions and projects",
    },
    Definition {
        name: "session_tab_next",
        default: DefaultBinding::Str("ctrl+tab,alt+down"),
        description: "Switch to next open tab",
    },
    Definition {
        name: "session_tab_previous",
        default: DefaultBinding::Str("ctrl+shift+tab,alt+up"),
        description: "Switch to previous open tab",
    },
    Definition {
        name: "session_tab_next_unread",
        default: DefaultBinding::Str("alt+shift+down"),
        description: "Switch to next unread tab",
    },
    Definition {
        name: "session_tab_previous_unread",
        default: DefaultBinding::Str("alt+shift+up"),
        description: "Switch to previous unread tab",
    },
    Definition {
        name: "session_tab_close",
        default: DefaultBinding::Str("<leader>w"),
        description: "Close current tab",
    },
    Definition {
        name: "session_tab_reopen",
        default: DefaultBinding::Str("ctrl+shift+t"),
        description: "Reopen last closed tab",
    },
    Definition {
        name: "session_timeline",
        default: DefaultBinding::Str("<leader>g"),
        description: "Show session timeline",
    },
    Definition {
        name: "session_fork",
        default: DefaultBinding::Str("none"),
        description: "Fork session from message",
    },
    Definition {
        name: "session_rename",
        default: DefaultBinding::Str("ctrl+r"),
        description: "Rename session",
    },
    Definition {
        name: "session_delete",
        default: DefaultBinding::Str("ctrl+d"),
        description: "Delete session",
    },
    Definition {
        name: "session_share",
        default: DefaultBinding::Str("none"),
        description: "Deprecated: session sharing was removed",
    },
    Definition {
        name: "session_unshare",
        default: DefaultBinding::Str("none"),
        description: "Deprecated: session sharing was removed",
    },
    Definition {
        name: "session_interrupt",
        default: DefaultBinding::Str("escape"),
        description: "Interrupt current session",
    },
    Definition {
        name: "session_background",
        default: DefaultBinding::Str("ctrl+b"),
        description: "Background blocking session tools",
    },
    Definition {
        name: "session_compact",
        default: DefaultBinding::Str("<leader>c"),
        description: "Compact the session",
    },
    Definition {
        name: "session_queued_prompts",
        default: DefaultBinding::Str("<leader>q"),
        description: "View queued prompts",
    },
    Definition {
        name: "queued_prompt_delete",
        default: DefaultBinding::Str("ctrl+d"),
        description: "Delete queued prompt",
    },
    Definition {
        name: "session_child_first",
        default: DefaultBinding::Str("down"),
        description: "Toggle subagent picker",
    },
    Definition {
        name: "session_parent",
        default: DefaultBinding::Str("up"),
        description: "Go to parent session",
    },
    Definition {
        name: "session_pin_toggle",
        default: DefaultBinding::Str("ctrl+f"),
        description: "Pin or unpin session in the session list",
    },
    Definition {
        name: "session_quick_switch_1",
        default: DefaultBinding::Str("<leader>1"),
        description: "Switch to session in quick slot 1",
    },
    Definition {
        name: "session_quick_switch_2",
        default: DefaultBinding::Str("<leader>2"),
        description: "Switch to session in quick slot 2",
    },
    Definition {
        name: "session_quick_switch_3",
        default: DefaultBinding::Str("<leader>3"),
        description: "Switch to session in quick slot 3",
    },
    Definition {
        name: "session_quick_switch_4",
        default: DefaultBinding::Str("<leader>4"),
        description: "Switch to session in quick slot 4",
    },
    Definition {
        name: "session_quick_switch_5",
        default: DefaultBinding::Str("<leader>5"),
        description: "Switch to session in quick slot 5",
    },
    Definition {
        name: "session_quick_switch_6",
        default: DefaultBinding::Str("<leader>6"),
        description: "Switch to session in quick slot 6",
    },
    Definition {
        name: "session_quick_switch_7",
        default: DefaultBinding::Str("<leader>7"),
        description: "Switch to session in quick slot 7",
    },
    Definition {
        name: "session_quick_switch_8",
        default: DefaultBinding::Str("<leader>8"),
        description: "Switch to session in quick slot 8",
    },
    Definition {
        name: "session_quick_switch_9",
        default: DefaultBinding::Str("<leader>9"),
        description: "Switch to session in quick slot 9",
    },
    Definition {
        name: "session_tab_select_1",
        default: DefaultBinding::Str("<leader>1,ctrl+1"),
        description: "Switch to tab 1",
    },
    Definition {
        name: "session_tab_select_2",
        default: DefaultBinding::Str("<leader>2,ctrl+2"),
        description: "Switch to tab 2",
    },
    Definition {
        name: "session_tab_select_3",
        default: DefaultBinding::Str("<leader>3,ctrl+3"),
        description: "Switch to tab 3",
    },
    Definition {
        name: "session_tab_select_4",
        default: DefaultBinding::Str("<leader>4,ctrl+4"),
        description: "Switch to tab 4",
    },
    Definition {
        name: "session_tab_select_5",
        default: DefaultBinding::Str("<leader>5,ctrl+5"),
        description: "Switch to tab 5",
    },
    Definition {
        name: "session_tab_select_6",
        default: DefaultBinding::Str("<leader>6,ctrl+6"),
        description: "Switch to tab 6",
    },
    Definition {
        name: "session_tab_select_7",
        default: DefaultBinding::Str("<leader>7,ctrl+7"),
        description: "Switch to tab 7",
    },
    Definition {
        name: "session_tab_select_8",
        default: DefaultBinding::Str("<leader>8,ctrl+8"),
        description: "Switch to tab 8",
    },
    Definition {
        name: "session_tab_select_9",
        default: DefaultBinding::Str("<leader>9,ctrl+9"),
        description: "Switch to tab 9",
    },
    Definition {
        name: "session_tab_select_10",
        default: DefaultBinding::Str("<leader>0,ctrl+0"),
        description: "Switch to tab 10",
    },
    Definition {
        name: "stash_delete",
        default: DefaultBinding::Str("ctrl+d"),
        description: "Delete stash entry",
    },
    Definition {
        name: "model_provider_list",
        default: DefaultBinding::Str("ctrl+a"),
        description: "Open provider list from model dialog",
    },
    Definition {
        name: "model_favorite_toggle",
        default: DefaultBinding::Str("ctrl+f"),
        description: "Toggle model favorite status",
    },
    Definition {
        name: "model_list",
        default: DefaultBinding::Str("<leader>m"),
        description: "List available models",
    },
    Definition {
        name: "model_cycle_recent",
        default: DefaultBinding::Str("f2"),
        description: "Next recently used model",
    },
    Definition {
        name: "model_cycle_recent_reverse",
        default: DefaultBinding::Str("shift+f2"),
        description: "Previous recently used model",
    },
    Definition {
        name: "model_cycle_favorite",
        default: DefaultBinding::Str("none"),
        description: "Next favorite model",
    },
    Definition {
        name: "model_cycle_favorite_reverse",
        default: DefaultBinding::Str("none"),
        description: "Previous favorite model",
    },
    Definition {
        name: "mcp_list",
        default: DefaultBinding::Str("none"),
        description: "List MCP servers",
    },
    Definition {
        name: "provider_connect",
        default: DefaultBinding::Str("none"),
        description: "Connect an integration",
    },
    Definition {
        name: "agent_list",
        default: DefaultBinding::Str("<leader>a"),
        description: "List agents",
    },
    Definition {
        name: "agent_cycle",
        default: DefaultBinding::Str("shift+tab"),
        description: "Next agent",
    },
    Definition {
        name: "agent_cycle_reverse",
        default: DefaultBinding::Str("none"),
        description: "Previous agent",
    },
    Definition {
        name: "variant_cycle",
        default: DefaultBinding::Str("ctrl+t"),
        description: "Cycle model variants",
    },
    Definition {
        name: "variant_list",
        default: DefaultBinding::Str("none"),
        description: "List model variants",
    },
    Definition {
        name: "messages_page_up",
        default: DefaultBinding::Str("pageup,ctrl+alt+b"),
        description: "Scroll messages up by one page",
    },
    Definition {
        name: "messages_page_down",
        default: DefaultBinding::Str("pagedown,ctrl+alt+f"),
        description: "Scroll messages down by one page",
    },
    Definition {
        name: "messages_line_up",
        default: DefaultBinding::Str("ctrl+alt+y"),
        description: "Scroll messages up by one line",
    },
    Definition {
        name: "messages_line_down",
        default: DefaultBinding::Str("ctrl+alt+e"),
        description: "Scroll messages down by one line",
    },
    Definition {
        name: "messages_half_page_up",
        default: DefaultBinding::Str("ctrl+alt+u"),
        description: "Scroll messages up by half page",
    },
    Definition {
        name: "messages_half_page_down",
        default: DefaultBinding::Str("ctrl+alt+d"),
        description: "Scroll messages down by half page",
    },
    Definition {
        name: "messages_first",
        default: DefaultBinding::Str("ctrl+g,home,alt+home"),
        description: "Navigate to first message",
    },
    Definition {
        name: "messages_last",
        default: DefaultBinding::Str("ctrl+alt+g,end"),
        description: "Navigate to last message",
    },
    Definition {
        name: "messages_next",
        default: DefaultBinding::Str("none"),
        description: "Navigate to next message",
    },
    Definition {
        name: "messages_previous",
        default: DefaultBinding::Str("none"),
        description: "Navigate to previous message",
    },
    Definition {
        name: "messages_next_user",
        default: DefaultBinding::Str("none"),
        description: "Navigate to next user message",
    },
    Definition {
        name: "messages_previous_user",
        default: DefaultBinding::Str("none"),
        description: "Navigate to previous user message",
    },
    Definition {
        name: "messages_last_user",
        default: DefaultBinding::Str("alt+end"),
        description: "Navigate to last user message",
    },
    Definition {
        name: "messages_copy",
        default: DefaultBinding::Str("<leader>y"),
        description: "Copy message",
    },
    Definition {
        name: "messages_undo",
        default: DefaultBinding::Str("<leader>u"),
        description: "Undo message",
    },
    Definition {
        name: "messages_redo",
        default: DefaultBinding::Str("<leader>r"),
        description: "Redo message",
    },
    Definition {
        name: "display_thinking",
        default: DefaultBinding::Str("none"),
        description: "Toggle thinking blocks visibility",
    },
    Definition {
        name: "prompt_submit",
        default: DefaultBinding::Str("none"),
        description: "Submit prompt",
    },
    Definition {
        name: "prompt_queue",
        default: DefaultBinding::Str("<leader>return"),
        description: "Queue prompt",
    },
    Definition {
        name: "prompt_editor_context_clear",
        default: DefaultBinding::Str("none"),
        description: "Clear editor context",
    },
    Definition {
        name: "prompt_images_view",
        default: DefaultBinding::Str("<leader>i"),
        description: "View image attachments",
    },
    Definition {
        name: "prompt_skills",
        default: DefaultBinding::Str("none"),
        description: "Open skill selector",
    },
    Definition {
        name: "prompt_stash",
        default: DefaultBinding::Str("none"),
        description: "Stash prompt",
    },
    Definition {
        name: "prompt_stash_pop",
        default: DefaultBinding::Str("none"),
        description: "Pop stashed prompt",
    },
    Definition {
        name: "prompt_stash_list",
        default: DefaultBinding::Str("none"),
        description: "List stashed prompts",
    },
    Definition {
        name: "input_clear",
        default: DefaultBinding::Str("ctrl+c"),
        description: "Clear input field",
    },
    Definition {
        name: "input_paste",
        default: DefaultBinding::Json(r#"{"key":"ctrl+v","preventDefault":false}"#),
        description: "Paste from clipboard",
    },
    Definition {
        name: "input_submit",
        default: DefaultBinding::Str("return"),
        description: "Submit input",
    },
    Definition {
        name: "input_newline",
        default: DefaultBinding::Str("shift+return,ctrl+return,alt+return,ctrl+j"),
        description: "Insert newline in input",
    },
    Definition {
        name: "input_move_left",
        default: DefaultBinding::Str("left,ctrl+b"),
        description: "Move cursor left in input",
    },
    Definition {
        name: "input_move_right",
        default: DefaultBinding::Str("right,ctrl+f"),
        description: "Move cursor right in input",
    },
    Definition {
        name: "input_move_up",
        default: DefaultBinding::Str("up"),
        description: "Move cursor up in input",
    },
    Definition {
        name: "input_move_down",
        default: DefaultBinding::Str("down"),
        description: "Move cursor down in input",
    },
    Definition {
        name: "input_select_left",
        default: DefaultBinding::Str("shift+left"),
        description: "Select left in input",
    },
    Definition {
        name: "input_select_right",
        default: DefaultBinding::Str("shift+right"),
        description: "Select right in input",
    },
    Definition {
        name: "input_select_up",
        default: DefaultBinding::Str("shift+up"),
        description: "Select up in input",
    },
    Definition {
        name: "input_select_down",
        default: DefaultBinding::Str("shift+down"),
        description: "Select down in input",
    },
    Definition {
        name: "input_line_home",
        default: DefaultBinding::Str("ctrl+a"),
        description: "Move to start of line in input",
    },
    Definition {
        name: "input_line_end",
        default: DefaultBinding::Str("ctrl+e"),
        description: "Move to end of line in input",
    },
    Definition {
        name: "input_select_line_home",
        default: DefaultBinding::Str("ctrl+shift+a"),
        description: "Select to start of line in input",
    },
    Definition {
        name: "input_select_line_end",
        default: DefaultBinding::Str("ctrl+shift+e"),
        description: "Select to end of line in input",
    },
    Definition {
        name: "input_visual_line_home",
        default: DefaultBinding::Str("alt+a"),
        description: "Move to start of visual line in input",
    },
    Definition {
        name: "input_visual_line_end",
        default: DefaultBinding::Str("alt+e"),
        description: "Move to end of visual line in input",
    },
    Definition {
        name: "input_select_visual_line_home",
        default: DefaultBinding::Str("alt+shift+a"),
        description: "Select to start of visual line in input",
    },
    Definition {
        name: "input_select_visual_line_end",
        default: DefaultBinding::Str("alt+shift+e"),
        description: "Select to end of visual line in input",
    },
    Definition {
        name: "input_buffer_home",
        default: DefaultBinding::Str("none"),
        description: "Move to start of buffer in input",
    },
    Definition {
        name: "input_buffer_end",
        default: DefaultBinding::Str("none"),
        description: "Move to end of buffer in input",
    },
    Definition {
        name: "input_select_buffer_home",
        default: DefaultBinding::Str("shift+home"),
        description: "Select to start of buffer in input",
    },
    Definition {
        name: "input_select_buffer_end",
        default: DefaultBinding::Str("shift+end"),
        description: "Select to end of buffer in input",
    },
    Definition {
        name: "input_delete_line",
        default: DefaultBinding::Str("ctrl+shift+d"),
        description: "Delete line in input",
    },
    Definition {
        name: "input_delete_to_line_end",
        default: DefaultBinding::Str("ctrl+k"),
        description: "Delete to end of line in input",
    },
    Definition {
        name: "input_delete_to_line_start",
        default: DefaultBinding::Str("ctrl+u"),
        description: "Delete to start of line in input",
    },
    Definition {
        name: "input_backspace",
        default: DefaultBinding::Str("backspace,shift+backspace"),
        description: "Backspace in input",
    },
    Definition {
        name: "input_delete",
        default: DefaultBinding::Str("ctrl+d,delete,shift+delete"),
        description: "Delete character in input",
    },
    Definition {
        name: "input_undo",
        default: DefaultBinding::Str("ctrl+-,super+z"),
        description: "Undo in input",
    },
    Definition {
        name: "input_redo",
        default: DefaultBinding::Str("ctrl+.,super+shift+z"),
        description: "Redo in input",
    },
    Definition {
        name: "input_word_forward",
        default: DefaultBinding::Str("alt+f,alt+right,ctrl+right"),
        description: "Move word forward in input",
    },
    Definition {
        name: "input_word_backward",
        default: DefaultBinding::Str("alt+b,alt+left,ctrl+left"),
        description: "Move word backward in input",
    },
    Definition {
        name: "input_select_word_forward",
        default: DefaultBinding::Str("alt+shift+f,alt+shift+right"),
        description: "Select word forward in input",
    },
    Definition {
        name: "input_select_word_backward",
        default: DefaultBinding::Str("alt+shift+b,alt+shift+left"),
        description: "Select word backward in input",
    },
    Definition {
        name: "input_delete_word_forward",
        default: DefaultBinding::Str("alt+d,alt+delete,ctrl+delete"),
        description: "Delete word forward in input",
    },
    Definition {
        name: "input_delete_word_backward",
        default: DefaultBinding::Str("ctrl+w,ctrl+backspace,alt+backspace"),
        description: "Delete word backward in input",
    },
    Definition {
        name: "input_select_all",
        default: DefaultBinding::Str("super+a"),
        description: "Select all in input",
    },
    Definition {
        name: "history_previous",
        default: DefaultBinding::Str("up"),
        description: "Previous history item",
    },
    Definition {
        name: "history_next",
        default: DefaultBinding::Str("down"),
        description: "Next history item",
    },
    Definition {
        name: "dialog.select.prev",
        default: DefaultBinding::Str("up,ctrl+p"),
        description: "Move to previous dialog item",
    },
    Definition {
        name: "dialog.select.next",
        default: DefaultBinding::Str("down,ctrl+n"),
        description: "Move to next dialog item",
    },
    Definition {
        name: "dialog.select.page_up",
        default: DefaultBinding::Str("pageup"),
        description: "Move up one page in dialog",
    },
    Definition {
        name: "dialog.select.page_down",
        default: DefaultBinding::Str("pagedown"),
        description: "Move down one page in dialog",
    },
    Definition {
        name: "dialog.select.home",
        default: DefaultBinding::Str("home"),
        description: "Move to first dialog item",
    },
    Definition {
        name: "dialog.select.end",
        default: DefaultBinding::Str("end"),
        description: "Move to last dialog item",
    },
    Definition {
        name: "dialog.select.submit",
        default: DefaultBinding::Str("return"),
        description: "Submit selected dialog item",
    },
    Definition {
        name: "dialog.prompt.submit",
        default: DefaultBinding::Str("return"),
        description: "Submit dialog prompt",
    },
    Definition {
        name: "dialog.project_copy.generate",
        default: DefaultBinding::Str("tab"),
        description: "Generate project copy name",
    },
    Definition {
        name: "dialog.move_session.new",
        default: DefaultBinding::Str("ctrl+m"),
        description: "New project copy",
    },
    Definition {
        name: "dialog.move_session.delete",
        default: DefaultBinding::Str("ctrl+d"),
        description: "Delete project copy",
    },
    Definition {
        name: "dialog.move_session.refresh",
        default: DefaultBinding::Str("ctrl+r"),
        description: "Refresh project copies",
    },
    Definition {
        name: "prompt.autocomplete.prev",
        default: DefaultBinding::Str("up,ctrl+p"),
        description: "Move to previous autocomplete item",
    },
    Definition {
        name: "prompt.autocomplete.next",
        default: DefaultBinding::Str("down,ctrl+n"),
        description: "Move to next autocomplete item",
    },
    Definition {
        name: "prompt.autocomplete.hide",
        default: DefaultBinding::Str("escape"),
        description: "Hide autocomplete",
    },
    Definition {
        name: "prompt.autocomplete.select",
        default: DefaultBinding::Str("return"),
        description: "Select autocomplete item",
    },
    Definition {
        name: "prompt.autocomplete.complete",
        default: DefaultBinding::Str("tab"),
        description: "Complete autocomplete item",
    },
    Definition {
        name: "permission.prompt.fullscreen",
        default: DefaultBinding::Str("ctrl+f"),
        description: "Toggle permission prompt fullscreen",
    },
    Definition {
        name: "plugins.toggle",
        default: DefaultBinding::Str("return"),
        description: "Toggle plugin",
    },
    Definition {
        name: "dialog.mcp.toggle",
        default: DefaultBinding::Str("space"),
        description: "Toggle MCP server",
    },
    Definition {
        name: "terminal_suspend",
        default: DefaultBinding::Str("ctrl+z"),
        description: "Suspend terminal",
    },
    Definition {
        name: "terminal_title_toggle",
        default: DefaultBinding::Str("none"),
        description: "Toggle terminal title",
    },
];
