//! The background service: CLI-owned service config (`cli/src/services/service-config.ts`), the
//! client-side discovery contract (`client/src/effect/service.ts`, `service-probe.ts`,
//! `service-contender.ts`, `pty-handoff.ts`) and termination.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use oc_server::service::{Registration, read_registration};
use oc_util::Global;
use oc_util::version::{CHANNEL, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::{Client, Endpoint, Req};

mod config;
mod contender;
mod probe;
mod pty_handoff;

pub use config::*;
pub use contender::*;
pub use probe::*;
pub use pty_handoff::*;

// ---------------------------------------------------------------------------------------------
// timing (`service-timing.ts`)

pub const POLL: Duration = Duration::from_millis(25);
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(2_000);
pub const SPAWN_DELAY: Duration = Duration::from_millis(5_000);
pub const MAX_SPAWN_DELAY: Duration = Duration::from_millis(30_000);
pub const ENSURE_LIMIT: Duration = Duration::from_millis(120_000);
pub const STOP_POLL: Duration = Duration::from_millis(50);
pub const STOP_ATTEMPTS: usize = 100;

/// `fs.rename(...).pipe(Effect.retry({ times: 20, schedule: Schedule.spaced("10 millis") }))`.
pub fn retry_rename(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if attempt >= 20 => return Err(e),
            Err(_) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

/// `ServiceConfig.processEnv`: the saved environment minus `XDG_STATE_HOME`. Clients find the service at its
/// registration under the state directory, so the service keeps the one it was launched with.
pub fn process_env<V>(mut env: indexmap::IndexMap<String, V>) -> indexmap::IndexMap<String, V> {
    env.shift_remove("XDG_STATE_HOME");
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_channel() {
        assert!(version_belongs_to_channel(Some("2.0.0"), "beta", "2.0.0"));
        assert!(version_belongs_to_channel(
            Some("0.0.0-beta-12"),
            "beta",
            "x"
        ));
        assert!(version_belongs_to_channel(
            Some("0.0.0-beta-12.3"),
            "beta",
            "x"
        ));
        assert!(!version_belongs_to_channel(
            Some("0.0.0-beta-x"),
            "beta",
            "x"
        ));
        assert!(!version_belongs_to_channel(None, "beta", "x"));
    }

    #[test]
    fn config_key_order_and_legacy() {
        let info = decode_info(r#"{"env":{"A":"1"},"port":5,"disabled":true}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&info).unwrap(),
            r#"{"disabled":true,"port":5,"env":{"A":"1"}}"#
        );
        assert!(decode_info(r#"{"port":0}"#).is_none());
        let (info, remote) = decode_legacy(r#"{"remote":true,"hostname":"h"}"#).unwrap();
        assert!(remote);
        assert_eq!(info.hostname.as_deref(), Some("h"));
    }

    #[test]
    fn remote_accepted_is_kept_in_schema_order() {
        let info =
            decode_info(r#"{"hostname":"h","remoteAccepted":true,"disabled":false}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&info).unwrap(),
            r#"{"disabled":false,"remoteAccepted":true,"hostname":"h"}"#
        );
        assert!(decode_info(r#"{"remoteAccepted":false}"#).is_none());
    }
}
