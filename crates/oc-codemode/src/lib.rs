//! Rust port of `@opencode/codemode`: a confined interpreter for a JavaScript subset that scripts host tools.

pub mod ast;
#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
mod bun_backend;
// Shared by bun_backend and by worker_rpc under jsc-prototype (jsc_backend
// uses worker_rpc::execute_tool_rpc); gating it bun-only left the
// jsc-prototype-only build with unresolved crate::bun_host_values paths.
#[cfg(any(
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ),
    all(feature = "jsc-prototype", target_os = "macos")
))]
mod bun_host_values;
pub mod catalog;
pub mod codemode;
pub mod data;
pub mod execute_tool;
pub mod glob;
pub mod host;
pub mod interp;
#[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
mod jsc_backend;
#[cfg(any(
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ),
    all(feature = "jsc-prototype", target_os = "macos")
))]
mod worker_rpc;
#[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
pub mod jsc_worker {
    /// Entry point for the packaged JavaScriptCore subprocess. The protocol is one JSON request and one JSON result
    /// over standard input/output; diagnostics stay on standard error.
    pub fn run_stdio() -> Result<(), String> {
        crate::jsc_backend::run_stdio_worker()
    }
}
#[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
pub mod jsc_prototype;
pub mod number;
pub mod object;
pub mod openapi;
pub mod parser;
pub mod path;
pub mod repl;
pub mod scan;
pub mod stdlib;
pub mod tool_runtime;
pub mod tool_schema;
pub mod value;
pub mod web;
