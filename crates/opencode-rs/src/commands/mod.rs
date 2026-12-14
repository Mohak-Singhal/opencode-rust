//! Command handlers (`cli/src/commands/handlers/**`).

pub mod auth;
pub mod machine;
pub mod mcp;
pub mod plugin;
pub mod session;
pub mod stats;
pub mod upgrade;

mod api;
mod debug;
mod launch;
mod pair;
mod remote_policy;
mod service_cmd;

use api::{api, models, reload};
pub use debug::wait_for_plugins;
use debug::{debug_agents, debug_config, debug_heap_dump, debug_paths};
use launch::{default_command, mini, serve};
use pair::pair;
use service_cmd::{
    restart_service, service_get, service_restart, service_set, service_start, service_status,
    service_stop, service_unset,
};

use oc_util::Global;
use serde_json::Value;

use crate::cli::Invocation;
use crate::cli::parse::Input;
use crate::connection::Args;
use crate::term::{EOL, write_stderr};

/// Server params (`--server`, `--standalone`) of an input.
pub fn server_args<'a>(input: &Input) -> Args<'a> {
    Args {
        server: input.str("server"),
        standalone: input.flag("standalone"),
        mismatch: None,
        autostart: None,
        on_start: None,
    }
}

pub fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// `JSON.stringify(value, null, 2)`
pub fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// Write `errorMessage(error) + EOL` to stderr and return exit code 1.
pub fn report(e: impl std::fmt::Display) -> i32 {
    write_stderr(&format!("{e}{EOL}"));
    1
}

pub async fn dispatch(global: &Global, inv: &Invocation) -> anyhow::Result<i32> {
    let input = &inv.input;
    match inv.name.as_str() {
        "" => default_command(global, input).await,
        "serve" => serve(global, input).await,
        "run" => crate::run::run(global, input).await,
        "mini" => mini(global, input).await,
        "models" => models(global, input).await,
        "reload" => reload(global, input).await,
        "api" => api(global, input).await,
        "pair" => pair(global, input).await,
        "machine add" => machine::add(global, input).await,
        "machine list" => machine::list(global, input).await,
        "machine remove" => machine::remove(global, input).await,
        "machine update" => machine::update(global, input).await,
        "stats" => stats::run(global, input).await,
        "acp" => crate::acp::run(global, input).await,
        "upgrade" => upgrade::upgrade(global, input).await,
        "uninstall" => upgrade::uninstall(global, input).await,
        "debug paths" => debug_paths(global, input),
        "debug config" => debug_config(global).await,
        "debug agents" => debug_agents(global).await,
        "debug heap-dump" => Ok(debug_heap_dump(global, input).await.unwrap_or_else(report)),
        "service start" => service_start(global).await,
        "service stop" => service_stop(global).await,
        "service restart" => service_restart(global).await,
        "service status" => service_status(global).await,
        "service get" => service_get(global, input).await,
        "service set" => service_set(global, input).await,
        "service unset" => service_unset(global, input).await,
        "session list" => session::list(global, input).await,
        "session delete" => session::delete(global, input).await,
        "session export" => session::export(global, input).await,
        "session import" => session::import(global, input).await,
        "auth list" => auth::list(global, input).await,
        "auth login" | "login" => auth::login(global, input).await,
        "auth logout" => auth::logout(global, input).await,
        "auth switch" => auth::switch(global, input).await,
        "auth export" => auth::export(global, input).await,
        "auth import" => auth::import(global, input).await,
        "mcp list" => mcp::list(global).await,
        "mcp add" => mcp::add(global, input),
        "mcp auth" => mcp::auth(global, input).await,
        "mcp logout" => mcp::logout(global, input).await,
        "plugin list" => plugin::list(global, input).await,
        "plugin add" => plugin::add(global, input).await,
        "plugin check" => plugin::check(global, input).await,
        "plugin update" => plugin::update(global, input).await,
        "plugin remove" => plugin::remove(global, input).await,
        other => anyhow::bail!("Unknown command: {other}"),
    }
}

#[cfg(test)]
mod tests;
