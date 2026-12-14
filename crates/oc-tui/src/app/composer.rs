//! Composer drawer above the prompt: Subagents / Shell / Terminals tabs
//! (`src/routes/session/composer/*`).

mod actions;
mod draw;
mod entries;
mod jobs;

use super::App;

pub use jobs::{busy_tab, owned_jobs, script_label, session_family};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Composer {
    pub tab: String,
    pub selected: usize,
}

/// One subagent row.
#[derive(Clone, Debug, PartialEq)]
pub struct SubagentEntry {
    pub id: String,
    pub agent: String,
    pub title: String,
    pub running: bool,
    /// Running jobs in its tree (2.4.1): a subagent stays active while any of them runs.
    pub jobs: Vec<String>,
    pub current: bool,
    pub prefix: String,
}

impl SubagentEntry {
    /// Running itself, or owning a running job.
    pub fn active(&self) -> bool {
        self.running || !self.jobs.is_empty()
    }
}

/// `busyCounts`: what a session has running, for the picker and the prompt footer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BusyCounts {
    pub scripts: usize,
    pub subagents: usize,
    pub shells: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScriptEntry {
    pub id: String,
    pub label: String,
    pub started_at: u64,
}

/// A composer tab label, followed by the tab id.
pub const TAB_CLICK: &str = "composer.tab:";

impl App {}

#[cfg(test)]
mod tests;
