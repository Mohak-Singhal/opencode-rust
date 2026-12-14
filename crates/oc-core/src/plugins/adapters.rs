//! Native adapters for tools, VCS, strategies, search, and OAuth supplied by plugins.

mod oauth;
mod search;
mod tools;
mod vcs;
mod worktree;

pub(super) use self::oauth::PluginOAuth;
pub use self::search::config_websearch_selection;
pub(super) use self::search::{PluginSearch, RenamedSearch};
pub(super) use self::tools::native_tool_error;
pub use self::tools::{EditedTool, PluginTool, declined_tool_error, with_cause};
pub(super) use self::vcs::{PluginVcs, native_vcs};
pub(super) use self::worktree::{PluginStrategy, native_worktree};
