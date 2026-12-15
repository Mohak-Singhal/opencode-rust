//! opencode core engine (mirrors `packages/core`).

pub mod agent;
pub mod aisdk;
pub mod app;
pub mod artifact;
pub mod attachment;
pub mod automation;
pub mod blob;
pub mod browser;
pub mod bus;
pub mod claude_agent;
pub mod codemode;
pub mod compaction;
pub mod config_watch;
pub mod console;
pub mod context_usage;
pub mod coordinator;
pub mod discovery;
pub mod env_secret;
pub mod environment;
pub mod errors;
pub mod fork_notice;
pub mod form;
pub mod generate;
pub mod goal;
pub mod home_memory;
pub mod host;
pub mod identity;
pub mod inbox;
pub mod instructions;
pub mod integrations;
pub mod job;
pub mod live_tool_metadata;
pub mod location;
pub mod lower;
pub mod machine;
pub mod mcp;
pub mod media_limit;
pub mod model_transport;
pub mod models;
pub mod permission;
pub mod plan;
pub mod plugin_request;
pub mod plugins;
pub mod policy;
pub mod project;
pub mod project_icon;
pub mod prompt;
pub mod provider_plugins;
pub mod pty;
pub mod publisher;
pub mod push;
pub mod recent_text;
pub mod reference;
pub mod restart;
pub mod retry;
pub mod runner;
pub mod services;
pub mod session;
pub mod shared_cache;
pub mod shell_cmd;
pub mod skills;
pub mod space;
pub mod step;
pub mod subagent_report;
pub mod thinking_signature;
pub mod transfer;
pub mod unsupported_media;
pub mod usage;
pub mod v1_import;
pub mod vcs;
pub mod verbosity;
pub mod video_generation;
pub mod voice;
pub mod wake;
pub mod warming;
pub mod wellknown_config;
pub mod wildcard;
pub mod workspace;
pub mod worktree;
pub mod yields;

// Old flat module paths, kept working after grouping into directory modules.
pub use blob::store as blob_store;
pub use codemode::agents as codemode_agents;
pub use codemode::bun as codemode_bun;
pub use codemode::diffs as codemode_diffs;
pub use codemode::job as codemode_job;
pub use console::artifacts as console_artifacts;
pub use console::config as console_config;
pub use console::usage_limits;
pub use console::watches as console_watches;
pub use context_usage::classify as context_usage_classify;
pub use instructions::state as instruction_state;
pub use mcp::events as mcp_events;
pub use mcp::skills as mcp_skills;
pub use provider_plugins::azure;
pub use provider_plugins::copilot;
pub use provider_plugins::litellm;
pub use provider_plugins::local as local_providers;
pub use provider_plugins::openai;
pub use provider_plugins::reload as provider_reload;
pub use session::history;
pub use session::search as session_search;
pub use session::title;
pub use skills::discovery as skill_discovery;

/// Gate H7: provider-stream defect/sibling settlement against upstream `session/runner/step.ts`.
#[cfg(test)]
mod step_settlement_tests;

#[cfg(test)]
mod media_limit_tests;

#[cfg(test)]
mod step_media_recovery_tests;

#[cfg(test)]
mod coordinator_settle_tests;

#[cfg(test)]
mod compaction_media_estimate_tests;
